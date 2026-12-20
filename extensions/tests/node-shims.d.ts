// Minimal Node type shims so tests typecheck without @types/node
// (no new dependency). Only the surface the tests use.
declare module "node:test" {
  export function test(name: string, fn: () => void | Promise<void>): void;
}
declare module "node:assert/strict" {
  const assert: {
    equal(actual: unknown, expected: unknown, message?: string): void;
    deepEqual(actual: unknown, expected: unknown, message?: string): void;
    ok(value: unknown, message?: string): void;
    match(value: string, pattern: RegExp, message?: string): void;
    doesNotMatch(value: string, pattern: RegExp, message?: string): void;
    rejects(
      promise: Promise<unknown>,
      validator?: ((err: never) => boolean) | RegExp,
    ): Promise<void>;
    throws(fn: () => unknown, validator?: ((err: never) => boolean) | RegExp): void;
  };
  export default assert;
}
declare module "node:fs" {
  export function readFileSync(path: string, encoding: string): string;
  export function readdirSync(path: string): string[];
  export function mkdtempSync(prefix: string): string;
  export function writeFileSync(path: string, data: string): void;
  export function mkdirSync(path: string, opts?: { recursive?: boolean }): void;
}
declare module "node:os" {
  export function tmpdir(): string;
}
declare module "node:path" {
  const path: { join(...parts: string[]): string };
  export default path;
}
declare module "node:crypto" {
  export function createHash(algo: string): {
    update(data: unknown): { digest(enc: string): string };
  };
}
