/**
 * Keeps the screen on while the page is open and visible, for a run watched from a phone. The browser drops the lock
 * whenever the page is hidden, so it's asked for again each time the page shows. Where there's no wake lock (an older
 * browser, a page not served securely) or it's refused (low battery), the screen sleeps as usual. Returns a stop.
 */
export function keepAwake(): () => void {
  let lock: WakeLockSentinel | undefined;
  let asking = false;
  let stopped = false;

  async function request(): Promise<void> {
    if (stopped || asking || document.visibilityState !== "visible" || !("wakeLock" in navigator)) {
      return;
    }

    if (lock !== undefined && !lock.released) {
      return;
    }

    asking = true;
    try {
      lock = await navigator.wakeLock.request("screen");
    } catch (refused) {
      console.debug("soundcheck: no screen wake lock", refused);
    }

    asking = false;

    if (stopped) {
      void lock?.release();
    }
  }

  function shown(): void {
    void request();
  }

  document.addEventListener("visibilitychange", shown);
  void request();
  return () => {
    stopped = true;
    document.removeEventListener("visibilitychange", shown);
    void lock?.release();
  };
}
