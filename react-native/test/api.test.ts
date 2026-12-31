import assert from 'node:assert/strict';
import { test } from 'node:test';

import { createOml, OmlError, type NativeOml, type NativePairingEvent } from '../src/api';

type Listener = (event: never) => void;

/** A native module that records what it was asked and lets a test send events. */
function fake(overrides: Partial<NativeOml> = {}) {
  const listeners = new Map<string, Set<Listener>>();
  const calls: unknown[][] = [];
  const native = {
    parseOffer: (text: string) => {
      calls.push(['parseOffer', text]);
      return { hostName: 'Desk', hostId: 'ab', expiresAt: 10 };
    },
    pair: async (...args: unknown[]) => void calls.push(['pair', ...args]),
    cancelPairing: async () => void calls.push(['cancelPairing']),
    hosts: async () => [{ id: 'ab', name: 'Desk', pairedAt: 1, lastReachedAt: null, needsPairingAgain: false }],
    forget: async (hostId: string) => {
      calls.push(['forget', hostId]);
      return { toldHost: true };
    },
    chat: async (...args: unknown[]) => {
      calls.push(['chat', ...args]);
      return {
        text: 'Hello.', complete: true, problem: null, model: 'm', usageJson: '{"prompt_tokens":3}',
        timings: { connectMs: 1, firstByteMs: 2, totalMs: 3, queueEstimateMs: null },
      };
    },
    stopChat: async (...args: unknown[]) => void calls.push(['stopChat', ...args]),
    forgetAll: async () => {
      calls.push(['forgetAll']);
      return {};
    },
    addListener: (event: string, listener: Listener) => {
      if (!listeners.has(event)) listeners.set(event, new Set());
      listeners.get(event)!.add(listener);
      return { remove: () => void listeners.get(event)!.delete(listener) };
    },
    ...overrides,
  } as unknown as NativeOml;
  const send = (event: string, payload: unknown) => {
    for (const listener of [...(listeners.get(event) ?? [])]) (listener as (e: unknown) => void)(payload);
  };
  const listening = () => [...listeners.values()].reduce((n, set) => n + set.size, 0);
  return { native, calls, send, listening };
}

const revoked = { code: 'grant_revoked', message: 'No longer paired.', needsPairingAgain: true, status: 403, detailsJson: '{"since":1}' };

test('without the native module nothing is available and calls say so', async () => {
  const oml = createOml(null);
  assert.equal(oml.isAvailable(), false);
  assert.throws(() => oml.parseOffer('x'), (e: OmlError) => e.code === 'unavailable');
  await assert.rejects(oml.hosts(), (e: OmlError) => e.code === 'unavailable');
  const events: string[] = [];
  oml.pair('x', {}, (e) => events.push(e.state === 'failed' ? e.error.code : e.state));
  assert.deepEqual(events, ['unavailable']);
});

test('an error from the native side becomes an OmlError with its fields', async () => {
  const { native } = fake({ hosts: async () => ({ error: revoked }) });
  await assert.rejects(createOml(native).hosts(), (e: OmlError) => {
    assert.ok(e instanceof OmlError);
    assert.equal(e.code, 'grant_revoked');
    assert.equal(e.message, 'No longer paired.');
    assert.equal(e.needsPairingAgain, true);
    assert.equal(e.status, 403);
    assert.deepEqual(e.details, { since: 1 });
    return true;
  });
});

test('details that are not a JSON object are dropped, not thrown', () => {
  for (const detailsJson of ['[1]', 'not json', '"text"', null]) {
    const error = new OmlError({ code: 'x', message: 'm', needsPairingAgain: false, detailsJson });
    assert.equal(error.details, null);
  }
});

test('a lost connection does not ask for a new pairing', () => {
  const lost = new OmlError({ code: 'connection_lost', message: 'Lost.', needsPairingAgain: false });
  assert.equal(lost.needsPairingAgain, false);
});

test('pairing reports the phrase, then the end, and stops listening', () => {
  const { native, calls, send, listening } = fake();
  const events: unknown[] = [];
  createOml(native).pair('offer', { oml: '0.1' }, (e) => events.push(e));
  const pairingId = calls[0]![1] as string;
  assert.deepEqual(calls[0], ['pair', pairingId, 'offer', '{"oml":"0.1"}']);
  const host = { id: 'ab', name: 'Desk', pairedAt: 1, lastReachedAt: 1, needsPairingAgain: false };
  send('onPairing', { pairingId: 'another', state: 'failed', error: revoked });
  send('onPairing', { pairingId, state: 'checkPhrase', phrase: '004010' } satisfies NativePairingEvent);
  send('onPairing', { pairingId, state: 'paired', host } satisfies NativePairingEvent);
  send('onPairing', { pairingId, state: 'checkPhrase', phrase: '999999' });
  assert.deepEqual(events, [{ state: 'checkPhrase', phrase: '004010' }, { state: 'paired', host }]);
  assert.equal(listening(), 0);
});

test('cancelling a pairing asks the native side, which answers with the end', () => {
  const { native, calls, send, listening } = fake();
  const events: string[] = [];
  const pairing = createOml(native).pair('offer', {}, (e) => events.push(e.state === 'failed' ? e.error.code : e.state));
  pairing.cancel();
  assert.deepEqual(calls[1], ['cancelPairing']);
  send('onPairing', { pairingId: calls[0]![1], state: 'failed', error: { code: 'cancelled', message: 'Cancelled.', needsPairingAgain: false } });
  assert.deepEqual(events, ['cancelled']);
  assert.equal(listening(), 0);
  pairing.cancel();
  assert.equal(calls.length, 2, 'a finished pairing was cancelled again');
});

test('a chat passes its limits, reports only its own pieces, and cleans up', async () => {
  let release!: () => void;
  const held = new Promise<void>((resolve) => (release = resolve));
  const { native, calls, send, listening } = fake();
  const real = native.chat;
  let requestId = '';
  native.chat = (async (...args: Parameters<NativeOml['chat']>) => {
    requestId = args[0];
    await held;
    return real(...args);
  }) as NativeOml['chat'];
  const pieces: string[] = [];
  const queue: unknown[] = [];
  const answer = createOml(native).chat(
    'ab',
    { model: 'chat', messages: [{ role: 'user', content: 'Hi' }] },
    { onDelta: (soFar) => pieces.push(soFar), onWaiting: (q) => queue.push(q), maxTotalMs: 5000 },
  );
  await new Promise((resolve) => setImmediate(resolve));
  assert.notEqual(requestId, '');
  send('onChatWaiting', { requestId, position: 2, estimatedWaitMs: null });
  send('onChatDelta', { requestId, piece: 'Hel' });
  send('onChatDelta', { requestId: 'another', piece: 'someone else' });
  send('onChatDelta', { requestId, piece: 'lo.' });
  release();
  const result = await answer;
  assert.deepEqual(calls[0], ['chat', requestId, 'ab', '{"model":"chat","messages":[{"role":"user","content":"Hi"}]}', null, 5000]);
  // Pieces cross the bridge; the callback gets the whole text so far.
  assert.deepEqual(pieces, ['Hel', 'Hello.']);
  assert.deepEqual(queue, [{ position: 2, estimatedWaitMs: null }]);
  assert.equal(result.text, 'Hello.');
  assert.equal(result.complete, true);
  assert.deepEqual(result.usage, { prompt_tokens: 3 });
  assert.equal(listening(), 0);
});

test('a cut-off answer comes back with its text and complete: false', async () => {
  const cut = { code: 'cut_off', message: 'The answer was cut off.', needsPairingAgain: false };
  const { native } = fake({
    chat: async () => ({
      text: 'Half an', complete: false, problem: cut, model: null, usageJson: null,
      timings: { connectMs: 1, firstByteMs: 2, totalMs: 3, queueEstimateMs: null },
    }),
  });
  const result = await createOml(native).chat('ab', { model: 'chat', messages: [] });
  assert.equal(result.text, 'Half an');
  assert.equal(result.complete, false);
  assert.equal(result.problem?.code, 'cut_off');
});

test('nothing answered rejects, and the listeners are removed', async () => {
  const { native, listening } = fake({ chat: async () => ({ error: revoked }) });
  await assert.rejects(
    createOml(native).chat('ab', { model: 'chat', messages: [] }, { onDelta: () => {} }),
    (e: OmlError) => e.code === 'grant_revoked' && e.needsPairingAgain,
  );
  assert.equal(listening(), 0);
});

test('a chat aborted before it starts sends nothing and comes back stopped', async () => {
  const { native, calls } = fake();
  const early = new AbortController();
  early.abort();
  const result = await createOml(native).chat('ab', { model: 'chat', messages: [] }, { signal: early.signal });
  assert.deepEqual({ text: result.text, complete: result.complete, code: result.problem?.code }, { text: '', complete: false, code: 'cancelled' });
  assert.equal(calls.length, 0);
});

test('the abort signal stops its own chat by name, once, and not after the end', async () => {
  const later = fake();
  let release!: () => void;
  const held = new Promise<void>((resolve) => (release = resolve));
  const real = later.native.chat;
  let sent = '';
  later.native.chat = (async (...args: Parameters<NativeOml['chat']>) => {
    sent = args[0];
    await held;
    return real(...args);
  }) as NativeOml['chat'];
  const controller = new AbortController();
  const answer = createOml(later.native).chat('cd', { model: 'chat', messages: [] }, { signal: controller.signal });
  await new Promise((resolve) => setImmediate(resolve));
  controller.abort();
  release();
  await answer;
  assert.deepEqual(later.calls.find((c) => c[0] === 'stopChat'), ['stopChat', 'cd', sent]);
  controller.abort();
  assert.equal(later.calls.filter((c) => c[0] === 'stopChat').length, 1);
});

test('a stop the native side rejects leaves no unhandled rejection and is reported, not taken for a stop', async () => {
  const unhandled: unknown[] = [];
  const note = (reason: unknown) => void unhandled.push(reason);
  process.on('unhandledRejection', note);
  try {
    for (const stopChat of [
      async () => {
        throw new Error('bridge gone');
      },
      () => {
        throw new Error('bridge gone');
      },
    ]) {
      const broken = fake({ stopChat: stopChat as NativeOml['stopChat'] });
      let release!: () => void;
      const held = new Promise<void>((resolve) => (release = resolve));
      const real = broken.native.chat;
      broken.native.chat = (async (...args: Parameters<NativeOml['chat']>) => {
        await held;
        return real(...args);
      }) as NativeOml['chat'];
      const controller = new AbortController();
      const answer = createOml(broken.native).chat('cd', { model: 'chat', messages: [] }, { signal: controller.signal });
      await new Promise((resolve) => setImmediate(resolve));
      controller.abort();
      await new Promise((resolve) => setImmediate(resolve));
      release();
      const result = await answer;
      // The chat ran on to its end; the failed stop is what `problem` says.
      assert.equal(result.text, 'Hello.');
      assert.equal(result.problem?.code, 'internal');
      assert.match(result.problem?.message ?? '', /could not be stopped: Error: bridge gone/);
    }
    await new Promise((resolve) => setImmediate(resolve));
    assert.deepEqual(unhandled, []);
  } finally {
    process.off('unhandledRejection', note);
  }
});

test('a second pairing is refused here and does not end the first', () => {
  const { native, calls, send } = fake();
  const oml = createOml(native);
  const first: string[] = [];
  const second: string[] = [];
  oml.pair('offer', {}, (e) => first.push(e.state));
  oml.pair('other', {}, (e) => second.push(e.state === 'failed' ? e.error.code : e.state)).cancel();
  assert.deepEqual(second, ['invalid_input']);
  assert.equal(calls.length, 1, 'the second pairing or its cancel reached the native side');
  send('onPairing', { pairingId: calls[0]![1], state: 'paired', host: { id: 'ab', pairedAt: 1, needsPairingAgain: false } });
  assert.deepEqual(first, ['paired']);
  oml.pair('third', {}, () => {});
  assert.equal(calls.length, 2, 'a pairing after the first ended was refused');
});

test('limits that are not milliseconds from 0 up are refused before anything is sent', async () => {
  const { native, calls } = fake();
  for (const bad of [Infinity, NaN, -1]) {
    await assert.rejects(
      createOml(native).chat('ab', { model: 'chat', messages: [] }, { maxTotalMs: bad }),
      (e: OmlError) => e.code === 'invalid_input',
    );
  }
  assert.equal(calls.length, 0);
});

test('a body with `stream` is refused before anything is sent', async () => {
  const { native, calls } = fake();
  const body = { model: 'chat', messages: [], stream: false } as never;
  await assert.rejects(createOml(native).chat('ab', body), (e: OmlError) => e.code === 'invalid_input');
  assert.equal(calls.length, 0);
});

test('a host marked on the native side as needing a new pairing is listed with the mark', async () => {
  const { native } = fake({
    hosts: async () => [
      { id: 'ab', name: 'Desk', pairedAt: 1, lastReachedAt: 2, needsPairingAgain: true },
      { id: 'cd', name: 'Laptop', pairedAt: 3, lastReachedAt: null, needsPairingAgain: false },
    ],
  });
  const listed = await createOml(native).hosts();
  assert.deepEqual(
    listed.map((h) => [h.id, h.needsPairingAgain]),
    [['ab', true], ['cd', false]],
  );
});

test('values the native side leaves out arrive as null', async () => {
  const { native, send, calls } = fake({
    parseOffer: () => ({ hostId: 'ab', expiresAt: 10 }),
    hosts: async () => [{ id: 'ab', pairedAt: 1 }],
    chat: async () => ({ text: 'Hi', complete: true, timings: { connectMs: 1, firstByteMs: 2, totalMs: 3 } }),
  });
  const oml = createOml(native);
  assert.deepEqual(oml.parseOffer('x'), { hostName: null, hostId: 'ab', expiresAt: 10 });
  assert.deepEqual(await oml.hosts(), [{ id: 'ab', name: null, pairedAt: 1, lastReachedAt: null, needsPairingAgain: false }]);
  const result = await oml.chat('ab', { model: 'chat', messages: [] });
  assert.deepEqual(
    { problem: result.problem, model: result.model, usage: result.usage, queue: result.timings.queueEstimateMs },
    { problem: null, model: null, usage: null, queue: null },
  );
  const events: unknown[] = [];
  oml.pair('offer', {}, (e) => events.push(e));
  send('onPairing', { pairingId: calls.find((c) => c[0] === 'pair')![1], state: 'paired', host: { id: 'ab', pairedAt: 1 } });
  assert.deepEqual(events, [
    { state: 'paired', host: { id: 'ab', name: null, pairedAt: 1, lastReachedAt: null, needsPairingAgain: false } },
  ]);
});

test('a native call that itself fails is `internal`, in every call', async () => {
  const boom = async () => {
    throw new Error('boom');
  };
  const { native } = fake({ hosts: boom, forget: boom, chat: boom });
  const oml = createOml(native);
  const internal = (e: OmlError) => e instanceof OmlError && e.code === 'internal' && e.message.includes('boom');
  await assert.rejects(oml.hosts(), internal);
  await assert.rejects(oml.forget('ab'), internal);
  await assert.rejects(oml.chat('ab', { model: 'chat', messages: [] }), internal);
});

test('a pairing whose native call returns without an end is ended here', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const { native, listening } = fake();
  const oml = createOml(native);
  const events: string[] = [];
  oml.pair('offer', {}, (e) => events.push(e.state === 'failed' ? e.error.code : e.state));
  await Promise.resolve();
  await Promise.resolve();
  assert.deepEqual(events, []);
  t.mock.timers.tick(1000);
  assert.deepEqual(events, ['internal']);
  assert.equal(listening(), 0);
  const second: string[] = [];
  oml.pair('offer', {}, (e) => second.push(e.state));
  assert.deepEqual(second, [], 'a new pairing was refused as already running');
});

test('forgetAll asks the native side once and passes its refusal on whole', async () => {
  const { native, calls } = fake();
  await createOml(native).forgetAll();
  assert.deepEqual(calls, [['forgetAll']]);
  const busy = { code: 'invalid_input', message: 'A pairing is running.', needsPairingAgain: false };
  const refusing = fake({ forgetAll: async () => ({ error: busy }) });
  await assert.rejects(createOml(refusing.native).forgetAll(), (e: OmlError) => e.code === 'invalid_input' && e.message === busy.message);
  await assert.rejects(createOml(null).forgetAll(), (e: OmlError) => e.code === 'unavailable');
});
