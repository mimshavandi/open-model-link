// The surface an app sees. It talks to the native module through `NativeOml`, so that it
// can be tested without a phone: see test/api.test.ts.

export type Host = {
  id: string;
  /** From the pairing offer. The host chose it and nothing verified it. */
  name: string | null;
  /** Unix time in seconds. */
  pairedAt: number;
  lastReachedAt: number | null;
  /**
   * True once a call to this host ended with `needsPairingAgain` (the host revoked this app,
   * for one). Pairing again with the host, or a chat that ends complete, clears it. The host
   * stays in the list until `forget`, so the app can offer to pair again or remove it.
   */
  needsPairingAgain: boolean;
};

export type OfferInfo = {
  /** Not verified: show it labelled so, and ask before pairing. */
  hostName: string | null;
  hostId: string;
  /** Unix time in seconds. */
  expiresAt: number;
};

export type PairingEvent =
  /** Six digits, for example "004010". Show them until the next event. */
  | { state: 'checkPhrase'; phrase: string }
  | { state: 'paired'; host: Host }
  /** Includes `refused`, `offer_expired` and `cancelled`. */
  | { state: 'failed'; error: OmlError };

export type Timings = {
  connectMs: number;
  firstByteMs: number;
  totalMs: number;
  queueEstimateMs: number | null;
};

export type ChatBody = {
  /** A capability id from the app's manifest, or a model id. */
  model: string;
  messages: { role: 'system' | 'user' | 'assistant'; content: string }[];
  max_completion_tokens?: number;
  temperature?: number;
  top_p?: number;
  stop?: string[];
  seed?: number;
};

export type ChatResult = {
  /** The whole answer, or what arrived of it. */
  text: string;
  /**
   * False when the answer ended early: stopped, cut off (for example because the app went
   * to the background), or too slow. `problem` says which.
   */
  complete: boolean;
  problem: OmlError | null;
  model: string | null;
  usage: { prompt_tokens?: number; completion_tokens?: number; [key: string]: unknown } | null;
  timings: Timings;
};

export type ChatOptions = {
  /** Called with the answer so far, each time it grows. */
  onDelta?: (soFar: string) => void;
  /** Called while the request waits in the host's queue. */
  onWaiting?: (queue: { position: number | null; estimatedWaitMs: number | null }) => void;
  /** The longest wait in the host's queue the app accepts. */
  maxWaitMs?: number;
  /** A limit for the whole answer. Without one, a host that keeps sending is not stopped. */
  maxTotalMs?: number;
  /**
   * Stops the chat. `chat` then resolves with what arrived and `complete: false`. If asking
   * the native side to stop fails, the chat runs on to its own end, and `problem` is
   * `internal` with the reason, unless the answer has a problem of its own. So a complete
   * answer can come back with `problem` set. Pass `maxTotalMs` as well: it ends a chat that
   * could not be stopped.
   */
  signal?: StopSignal;
};

/** What `chat` uses of an `AbortSignal`: pass `new AbortController().signal`. */
export type StopSignal = {
  readonly aborted: boolean;
  addEventListener(type: 'abort', listener: () => void): void;
  removeEventListener(type: 'abort', listener: () => void): void;
};

/** What the native side reports for an error. */
export type NativeError = {
  code: string;
  message: string;
  needsPairingAgain: boolean;
  status?: number | null;
  param?: string | null;
  detailsJson?: string | null;
};

/**
 * An error from the host or from the client.
 *
 * `code` is the host's error type (`grant_revoked`, `queue_full`, ...) or one of the
 * client's own: `offer_invalid`, `offer_expired`, `relay_not_supported`, `unreachable`,
 * `connection_lost`, `closed_by_host`, `cut_off`, `timeout`, `cancelled`, `invalid_input`,
 * `protocol`, `not_paired`, `refused`, `keychain`, `storage`, `unavailable`, and `internal`
 * when the native call itself failed.
 *
 * `unreachable` is also what a refused local-network permission looks like on iOS: there
 * is no error of its own for it.
 */
export class OmlError extends Error {
  readonly code: string;
  /** True when the app should stop and ask the person to pair again, rather than retry. */
  readonly needsPairingAgain: boolean;
  readonly status: number | null;
  readonly param: string | null;
  /** The host's details, as the host sent them: treat them as text from outside. */
  readonly details: Record<string, unknown> | null;

  constructor(from: NativeError) {
    super(from.message);
    this.name = 'OmlError';
    this.code = from.code;
    this.needsPairingAgain = from.needsPairingAgain;
    this.status = from.status ?? null;
    this.param = from.param ?? null;
    this.details = parseObject(from.detailsJson);
  }
}

// The native side leaves a value that is absent out, so it arrives as `undefined`.
type NativeHost = { id: string; name?: string | null; pairedAt: number; lastReachedAt?: number | null; needsPairingAgain?: boolean };
type Failed = { error: NativeError };
type Subscription = { remove(): void };

/** What the native module offers. Protocol errors come back as `{ error }`, not as rejections. */
export type NativeOml = {
  parseOffer(text: string): { hostName?: string | null; hostId: string; expiresAt: number } | Failed;
  pair(pairingId: string, offerText: string, manifestJson: string): Promise<void>;
  cancelPairing(): Promise<void>;
  hosts(): Promise<NativeHost[] | Failed>;
  forget(hostId: string): Promise<{ toldHost: boolean } | Failed>;
  forgetAll(): Promise<Record<string, never> | Failed>;
  chat(
    requestId: string,
    hostId: string,
    bodyJson: string,
    maxWaitMs: number | null,
    maxTotalMs: number | null,
  ): Promise<
    | {
        text: string;
        complete: boolean;
        problem?: NativeError | null;
        model?: string | null;
        usageJson?: string | null;
        timings: { connectMs: number; firstByteMs: number; totalMs: number; queueEstimateMs?: number | null };
      }
    | Failed
  >;
  stopChat(hostId: string, requestId: string): Promise<void>;
  addListener(event: 'onPairing', listener: (e: NativePairingEvent) => void): Subscription;
  /** Each new piece of the answer, in order: the whole text is put together on this side. */
  addListener(event: 'onChatDelta', listener: (e: { requestId: string; piece: string }) => void): Subscription;
  addListener(
    event: 'onChatWaiting',
    listener: (e: { requestId: string; position?: number | null; estimatedWaitMs?: number | null }) => void,
  ): Subscription;
};

export type NativePairingEvent = { pairingId: string } & (
  | { state: 'checkPhrase'; phrase: string }
  | { state: 'paired'; host: NativeHost }
  | { state: 'failed'; error: NativeError }
);

export type Oml = {
  /** False in a build without the native module, and on platforms other than iOS. */
  isAvailable(): boolean;
  /** Reads a pairing offer. Nothing is sent. Throws `offer_invalid` or `offer_expired`. */
  parseOffer(text: string): OfferInfo;
  /**
   * Pairs with the host of an offer. Call it after the person confirmed the host's name.
   * One pairing at a time. `cancel` gives up and tells the host.
   */
  pair(offerText: string, manifest: object, onEvent: (event: PairingEvent) => void): { cancel(): void };
  hosts(): Promise<Host[]>;
  /**
   * Removes the host and its key from the phone. `toldHost` is false when the host could
   * not be reached: it then still lists the app until its user revokes it there. Reaching
   * the host comes first, so this takes up to the 10-second connect wait with the host off
   * or on another network, and up to the 30-second response wait with a host that is
   * reached but doesn't answer: show that something is happening. A chat with the host that is
   * running or connecting comes back stopped, and one started meanwhile is refused
   * (`not_paired`). A host that is not paired (or already forgotten) is `not_paired`; a
   * second `forget` of the same host while one runs is `invalid_input`.
   */
  forget(hostId: string): Promise<{ toldHost: boolean }>;
  /**
   * Removes every host and key of this app from the phone, for a list of hosts that can't be
   * read (`storage`), which nothing else mends. Call it only after the person agreed: no host
   * is told, so each still lists the app until its user revokes it there. Rejects with
   * `invalid_input` while a pairing runs or another `forgetAll` does; running chats are
   * stopped, and a chat started meanwhile fails with `not_paired`.
   */
  forgetAll(): Promise<void>;
  /**
   * Sends a chat request. Rejects with an `OmlError` when nothing was answered. Resolves
   * with `complete: false` when part of an answer arrived or the chat was stopped.
   */
  chat(hostId: string, body: ChatBody, options?: ChatOptions): Promise<ChatResult>;
};

const UNAVAILABLE: NativeError = {
  code: 'unavailable',
  message: 'Open Model Link is not part of this build.',
  needsPairingAgain: false,
};

function failed(value: unknown): value is Failed {
  return typeof value === 'object' && value !== null && 'error' in value;
}

function host(from: NativeHost): Host {
  return {
    id: from.id, name: from.name ?? null, pairedAt: from.pairedAt, lastReachedAt: from.lastReachedAt ?? null,
    // A native build from before the mark sends none.
    needsPairingAgain: from.needsPairingAgain ?? false,
  };
}

// The one timer this file uses. It is in every JavaScript runtime; this file is checked
// without a runtime's types.
declare function setTimeout(handler: () => void, ms: number): unknown;

/** A native call that itself failed, which no call here is meant to do, is `internal`. */
async function sent<T>(call: Promise<T>): Promise<T> {
  try {
    return await call;
  } catch (reason) {
    throw new OmlError({ ...UNAVAILABLE, code: 'internal', message: String(reason) });
  }
}

function parseObject(json: string | null | undefined): Record<string, unknown> | null {
  if (!json) return null;
  try {
    const value: unknown = JSON.parse(json);
    return typeof value === 'object' && value !== null && !Array.isArray(value)
      ? (value as Record<string, unknown>)
      : null;
  } catch {
    return null;
  }
}

export function createOml(native: NativeOml | null): Oml {
  // Names for pairings and chats. They start differently each time the JavaScript side
  // starts, so that an event for an earlier run of it is not taken for one of this run.
  const session = Date.now().toString(36);
  let count = 0;
  let pairing: string | null = null;

  function need(): NativeOml {
    if (!native) throw new OmlError(UNAVAILABLE);
    return native;
  }

  return {
    isAvailable: () => native !== null,

    parseOffer(text) {
      const result = need().parseOffer(text);
      if (failed(result)) throw new OmlError(result.error);
      return { hostName: result.hostName ?? null, hostId: result.hostId, expiresAt: result.expiresAt };
    },

    pair(offerText, manifest, onEvent) {
      const fail = (code: string, message: string) => {
        onEvent({ state: 'failed', error: new OmlError({ ...UNAVAILABLE, code, message }) });
        return { cancel() {} };
      };
      if (!native) return fail(UNAVAILABLE.code, UNAVAILABLE.message);
      if (pairing !== null) return fail('invalid_input', 'A pairing is already running.');
      let manifestJson: string;
      try {
        manifestJson = JSON.stringify(manifest);
      } catch (reason) {
        return fail('invalid_input', `The manifest is not JSON: ${String(reason)}`);
      }
      const pairingId = `${session}-pair-${++count}`;
      pairing = pairingId;
      const end = () => {
        if (pairing === pairingId) pairing = null;
        listening.remove();
      };
      const listening = native.addListener('onPairing', (event) => {
        // Only this pairing's events: the native side names the pairing in each.
        if (pairing !== pairingId || event.pairingId !== pairingId) return;
        if (event.state === 'failed') {
          end();
          onEvent({ state: 'failed', error: new OmlError(event.error) });
        } else if (event.state === 'paired') {
          end();
          onEvent({ state: 'paired', host: host(event.host) });
        } else {
          onEvent({ state: 'checkPhrase', phrase: event.phrase });
        }
      });
      const lost = (message: string) => {
        if (pairing !== pairingId) return;
        end();
        fail('internal', message);
      };
      native.pair(pairingId, offerText, manifestJson).then(
        // The native call returns after its last event. If that event never came, this
        // ends the pairing here, a moment later so that an event on its way still counts.
        () => setTimeout(() => lost('The pairing ended without a result.'), 1000),
        (reason: unknown) => lost(String(reason)),
      );
      return {
        cancel() {
          // The native side answers with a `failed` event that says `cancelled`.
          if (pairing === pairingId) void native.cancelPairing();
        },
      };
    },

    async hosts() {
      const result = await sent(need().hosts());
      if (failed(result)) throw new OmlError(result.error);
      return result.map(host);
    },

    async forget(hostId) {
      const result = await sent(need().forget(hostId));
      if (failed(result)) throw new OmlError(result.error);
      return result;
    },

    async forgetAll() {
      const result = await sent(need().forgetAll());
      if (failed(result)) throw new OmlError(result.error);
    },

    async chat(hostId, body, options = {}) {
      const module = need();
      const { onDelta, onWaiting, signal } = options;
      if ('stream' in body) {
        throw new OmlError({ ...UNAVAILABLE, code: 'invalid_input', message: 'Leave `stream` out: the answer is always streamed.' });
      }
      for (const [name, limit] of [['maxWaitMs', options.maxWaitMs], ['maxTotalMs', options.maxTotalMs]] as const) {
        if (limit != null && !(Number.isFinite(limit) && limit >= 0)) {
          throw new OmlError({ ...UNAVAILABLE, code: 'invalid_input', message: `\`${name}\` is a number of milliseconds from 0 up.` });
        }
      }
      let bodyJson: string;
      try {
        bodyJson = JSON.stringify(body);
      } catch (reason) {
        throw new OmlError({ ...UNAVAILABLE, code: 'invalid_input', message: `The body is not JSON: ${String(reason)}` });
      }
      if (signal?.aborted) {
        // Stopped before it was sent: nothing goes to the host.
        return {
          text: '', complete: false, model: null, usage: null,
          problem: new OmlError({ ...UNAVAILABLE, code: 'cancelled', message: 'The chat was stopped.' }),
          timings: { connectMs: 0, firstByteMs: 0, totalMs: 0, queueEstimateMs: null },
        };
      }
      const requestId = `${session}-chat-${++count}`;
      const listening: Subscription[] = [];
      if (onDelta) {
        let soFar = '';
        listening.push(
          module.addListener('onChatDelta', (e) => {
            if (e.requestId !== requestId) return;
            soFar += e.piece;
            onDelta(soFar);
          }),
        );
      }
      if (onWaiting) {
        listening.push(
          module.addListener(
            'onChatWaiting',
            (e) =>
              e.requestId === requestId &&
              onWaiting({ position: e.position ?? null, estimatedWaitMs: e.estimatedWaitMs ?? null }),
          ),
        );
      }
      // By name, so that it can only stop this chat, also when it overtakes it.
      let stopFailed: OmlError | null = null;
      const stop = () => {
        let stopping: Promise<void>;
        try {
          stopping = module.stopChat(hostId, requestId);
        } catch (reason) {
          stopping = Promise.reject(reason);
        }
        stopping.catch((reason: unknown) => {
          stopFailed = new OmlError({ ...UNAVAILABLE, code: 'internal', message: `The chat could not be stopped: ${String(reason)}` });
        });
      };
      signal?.addEventListener('abort', stop);
      try {
        const result = await sent(module.chat(requestId, hostId, bodyJson, options.maxWaitMs ?? null, options.maxTotalMs ?? null));
        if (failed(result)) throw new OmlError(result.error);
        return {
          text: result.text,
          complete: result.complete,
          problem: result.problem ? new OmlError(result.problem) : stopFailed,
          model: result.model ?? null,
          usage: parseObject(result.usageJson),
          timings: { ...result.timings, queueEstimateMs: result.timings.queueEstimateMs ?? null },
        };
      } finally {
        signal?.removeEventListener('abort', stop);
        for (const one of listening) one.remove();
      }
    },
  };
}
