// Audio player detection. Tries paplay, pw-play, aplay, then ffplay -nodisp, in that order, on PATH. Pure except
// findOnPath, which checks the file system. Tests pass their own PATH with fake binaries.
import { accessSync, constants, statSync } from "node:fs";
import { delimiter, join } from "node:path";

export interface PlayerCommand {
  name: string;
  // Arguments before the file name.
  flags: string[];
}

export const PLAYERS: readonly PlayerCommand[] = [
  { name: "paplay", flags: [] },
  { name: "pw-play", flags: [] },
  { name: "aplay", flags: ["-q"] },
  { name: "ffplay", flags: ["-nodisp", "-autoexit", "-loglevel", "quiet"] },
];

// Windows finds .exe files only. A PATH there is ';' separated, and its entries can hold a drive colon.
function executableNames(name: string): string[] {
  return process.platform === "win32" ? [`${name}.exe`] : [name];
}

export function findOnPath(name: string, pathEnv: string): string | null {
  for (const dir of pathEnv.split(delimiter)) {
    if (dir === "") continue;
    for (const file of executableNames(name)) {
      const candidate = join(dir, file);
      try {
        if (!statSync(candidate).isFile()) continue;
        accessSync(candidate, constants.X_OK);
        return candidate;
      } catch {
        // not here, try the next name or directory
      }
    }
  }
  return null;
}

export interface DetectedPlayer {
  name: string;
  bin: string;
  // Full argv for one file.
  argv: (file: string) => string[];
}

export function detectPlayer(pathEnv: string = process.env.PATH ?? "", find = findOnPath): DetectedPlayer | null {
  for (const player of PLAYERS) {
    const bin = find(player.name, pathEnv);
    if (bin) return { name: player.name, bin, argv: (file) => [bin, ...player.flags, file] };
  }
  return null;
}
