// Just enough of node:sqlite for the lineage test, which applies the REAL 0001_init.sql to an in-memory database.
// @types/node is deliberately not a dependency (S1 note 6). Test-only; nothing in the app imports node:sqlite.
declare module "node:sqlite" {
  type Row = Record<string, unknown>;
  export class StatementSync {
    run(...params: unknown[]): { changes: number | bigint; lastInsertRowid: number | bigint };
    get(...params: unknown[]): Row | undefined;
    all(...params: unknown[]): Row[];
  }
  export class DatabaseSync {
    constructor(path: string);
    exec(sql: string): void;
    prepare(sql: string): StatementSync;
    close(): void;
  }
}
