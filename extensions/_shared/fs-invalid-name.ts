// On Windows, lstat of a string that cannot be a file name (invalid Unicode, or characters like < > | ?) throws
// ECHARSET or EINVAL, even with throwIfNoEntry: false. cc-safety-net probes heredoc text as candidate paths with
// exactly that call and only tolerates ENAMETOOLONG, so a harmless heredoc made it "fail closed" and block the command.
// Such a name cannot exist, so for callers that asked for no throw on a missing entry the answer is "no entry".
// Process-wide and narrow: only lstatSync/statSync, only with throwIfNoEntry: false, only these two codes.
import fs from "node:fs";
import { syncBuiltinESMExports } from "node:module";

const INVALID_NAME = new Set(["ECHARSET", "EINVAL"]);
const MARK = Symbol.for("spidair.fs-invalid-name");

type StatFn = (path: fs.PathLike, options?: fs.StatSyncOptions) => unknown;

function wrap(original: StatFn): StatFn {
  const wrapped: StatFn = function (this: unknown, path, options) {
    try {
      return original.call(this, path, options);
    } catch (err) {
      const code = (err as NodeJS.ErrnoException | undefined)?.code;
      if (options?.throwIfNoEntry === false && code !== undefined && INVALID_NAME.has(code)) return undefined;
      throw err;
    }
  };
  (wrapped as unknown as Record<symbol, boolean>)[MARK] = true;
  return wrapped;
}

export function installInvalidNameGuard(): boolean {
  const target = fs as unknown as Record<string, StatFn>;
  if ((target.lstatSync as unknown as Record<symbol, boolean>)[MARK]) return false;
  target.lstatSync = wrap(target.lstatSync);
  target.statSync = wrap(target.statSync);
  syncBuiltinESMExports();
  return true;
}
