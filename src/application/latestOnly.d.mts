export interface LatestOnly {
  begin(): number;
  isCurrent(token: number): boolean;
  cancel(): void;
}

export function createLatestOnly(): LatestOnly;

export interface SnapshotReplay<T> {
  begin(): void;
  note(event: T): void;
  end(): T[];
}

export function createSnapshotReplay<T>(): SnapshotReplay<T>;
