// Just enough of node:fs for init.ts's node-only branch and the source-scan test.
// @types/node is deliberately not a dependency (S1 note 6).
declare module "node:fs/promises" {
  export function readFile(path: URL | string): Promise<Uint8Array>;
}
declare module "node:fs" {
  export function readdirSync(path: URL): string[];
  export function readFileSync(path: URL | string, encoding: "utf8"): string;
  export function statSync(path: URL): { isDirectory(): boolean };
}
