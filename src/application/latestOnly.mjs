/**
 * Keeps only the newest of several overlapping async answers. Pure and
 * runtime-independent, tested with node:test.
 *
 *   const latest = createLatestOnly();
 *   const token = latest.begin();
 *   const answer = await ask();
 *   if (latest.isCurrent(token)) apply(answer);
 */
export function createLatestOnly() {
  let generation = 0;
  return {
    /** A token for a new question; every earlier token stops being current. */
    begin: () => ++generation,
    /** True while no newer question was asked and nothing was cancelled. */
    isCurrent: (token) => token === generation,
    /** Drops whatever is in flight. */
    cancel: () => {
      generation += 1;
    },
  };
}

/**
 * Keeps the events that arrive while a snapshot is on its way, so they can be
 * applied again on top of it: the snapshot may be older than they are.
 */
export function createSnapshotReplay() {
  let held = null;
  return {
    /** A snapshot is asked for. Events from before it are part of it. */
    begin: () => {
      held = [];
    },
    note: (event) => {
      held?.push(event);
    },
    /** The snapshot is here: the events to apply again, oldest first. */
    end: () => {
      const events = held ?? [];
      held = null;
      return events;
    },
  };
}
