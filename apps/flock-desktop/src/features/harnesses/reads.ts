/** A push, disconnect or close retires both the result and its deduplication slot. */
export function createReadGate() {
  let pending: Promise<void> | undefined;
  let generation = 0;
  function invalidate() {
    generation++;
    pending = undefined;
  }
  function read<T>(load: () => Promise<T>, publish: (result: T) => void, force = false,
    fail?: (error: unknown) => void) {
    if (pending && !force) return pending;
    const ticket = ++generation;
    pending = Promise.resolve().then(async () => {
      if (generation !== ticket) return;
      try {
        const value = await load();
        if (generation === ticket) publish(value);
      } catch (reason) {
        if (generation === ticket) {
          if (fail) fail(reason);
          else throw reason;
        }
      } finally {
        if (generation === ticket) pending = undefined;
      }
    });
    return pending;
  }
  return { read, invalidate, get busy() { return !!pending; } };
}
