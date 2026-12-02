// Drives keepAwake() with a stand-in document and navigator, so asking again when the page shows and failing quietly
// are checked without a browser.
import assert from "node:assert/strict";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import * as esbuild from "esbuild";

const built = await esbuild.build({
  entryPoints: [fileURLToPath(new URL("../src/awake.ts", import.meta.url))],
  bundle: true,
  format: "esm",
  platform: "node",
  write: false,
});

const { keepAwake } = await import(
  `data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`
);

/** A page with a wake lock that `request` answers; returns what was asked for and how to hide and show the page. */
function setUp(t, wakeLock) {
  const listeners = new Set();
  const page = {
    visibilityState: "visible",
    addEventListener: (name, listener) => {
      assert.equal(name, "visibilitychange");
      listeners.add(listener);
    },
    removeEventListener: (_name, listener) => {
      listeners.delete(listener);
    },
  };
  const before = {
    document: Object.getOwnPropertyDescriptor(globalThis, "document"),
    navigator: Object.getOwnPropertyDescriptor(globalThis, "navigator"),
  };
  Object.defineProperty(globalThis, "document", { value: page, configurable: true });
  Object.defineProperty(globalThis, "navigator", {
    value: wakeLock === undefined ? {} : { wakeLock },
    configurable: true,
  });
  t.after(() => {
    for (const [name, was] of Object.entries(before)) {
      if (was === undefined) {
        delete globalThis[name];
      } else {
        Object.defineProperty(globalThis, name, was);
      }
    }
  });
  return {
    listeners,
    show: async (visible) => {
      page.visibilityState = visible ? "visible" : "hidden";
      for (const listener of listeners) {
        listener();
      }

      await new Promise((done) => setImmediate(done));
    },
  };
}

/** A wake lock whose sentinels the test can drop, as the browser does when the page is hidden. */
function fakeWakeLock() {
  const locks = [];
  return {
    locks,
    request: async (type) => {
      assert.equal(type, "screen");
      const lock = {
        released: false,
        release: async () => {
          lock.released = true;
        },
      };
      locks.push(lock);
      return lock;
    },
  };
}

test("the lock is asked for on load and again each time the page shows", async (t) => {
  const wakeLock = fakeWakeLock();
  const page = setUp(t, wakeLock);
  const stop = keepAwake();
  await page.show(true);
  assert.equal(wakeLock.locks.length, 1, "one lock while it's held");

  wakeLock.locks[0].released = true;
  await page.show(false);
  assert.equal(wakeLock.locks.length, 1, "nothing is asked for while hidden");
  await page.show(true);
  assert.equal(wakeLock.locks.length, 2);

  stop();
  await page.show(true);
  assert.equal(wakeLock.locks[1].released, true);
  assert.equal(wakeLock.locks.length, 2);
  assert.equal(page.listeners.size, 0);
});

test("a browser without wake locks is left alone", async (t) => {
  const debug = t.mock.method(console, "debug", () => {});
  const none = setUp(t, undefined);
  keepAwake()();
  await none.show(true);
  assert.equal(debug.mock.callCount(), 0);
});

test("a refused lock says so once, at debug level, and nothing else", async (t) => {
  const debug = t.mock.method(console, "debug", () => {});
  const error = t.mock.method(console, "error", () => {});
  const refusing = setUp(t, {
    request: async () => {
      throw new DOMException("low battery", "NotAllowedError");
    },
  });
  const stop = keepAwake();
  await refusing.show(false);
  assert.equal(debug.mock.callCount(), 1, "one debug line");
  assert.equal(error.mock.callCount(), 0);
  stop();
});
