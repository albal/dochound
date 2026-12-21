// Request/reply over a Native Messaging port to the DocHound shim and daemon.
//
// Each request carries an `id`; the reply with the same `id` settles it. A
// reply with `result: "error"` rejects with a DaemonError.

export class DaemonError extends Error {
  constructor(code, message) {
    super(message);
    this.name = "DaemonError";
    this.code = code;
  }
}

/**
 * Wraps a port from `runtime.connectNative("dochound")`.
 * @returns {{ request(body: object): Promise<object>, closed: boolean }}
 */
export function connectDaemon(port) {
  let nextId = 1;
  const pending = new Map();
  const client = {
    closed: false,
    request(body) {
      if (client.closed) return Promise.reject(new DaemonError("unavailable", "the native host is not connected"));
      const id = nextId++;
      return new Promise((resolve, reject) => {
        pending.set(id, { resolve, reject });
        try {
          port.postMessage({ id, ...body });
        } catch (e) {
          pending.delete(id);
          reject(e);
        }
      });
    },
  };

  port.onMessage.addListener((reply) => {
    const waiter = pending.get(reply.id);
    if (!waiter) return;
    pending.delete(reply.id);
    if (reply.result === "error") waiter.reject(new DaemonError(reply.code, reply.message));
    else waiter.resolve(reply);
  });

  port.onDisconnect.addListener((p) => {
    client.closed = true;
    const reason = p?.error?.message ?? "the native host disconnected";
    for (const { reject } of pending.values()) reject(new DaemonError("unavailable", reason));
    pending.clear();
  });

  return client;
}
