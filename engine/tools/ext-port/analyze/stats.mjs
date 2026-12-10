// stats.mjs: counts of one translation (mapped, returns, effects, TODO statements, their reasons and categories, fail-closed).

/** An empty count record. */
export const ZERO = () => ({
  mapped: 0, returns: 0, effects: {}, unsupported: {}, todoStatements: 0, todoLines: 0, todoReasons: {}, todoCategories: {}, failClosed: [],
});

/** Adds the counts of `from` into `into` (both shaped like ZERO()). */
export function mergeInto(into, from) {
  if (!from) return into;
  into.mapped += from.mapped ?? 0;
  into.returns += from.returns ?? 0;
  into.todoStatements += from.todoStatements ?? 0;
  into.todoLines += from.todoLines ?? 0;
  for (const [k, v] of Object.entries(from.effects ?? {})) into.effects[k] = (into.effects[k] ?? 0) + v;
  for (const [k, v] of Object.entries(from.unsupported ?? {})) into.unsupported[k] = (into.unsupported[k] ?? 0) + v;
  for (const [k, v] of Object.entries(from.todoReasons ?? {})) {
    const cur = into.todoReasons[k] ?? { statements: 0, lines: 0, at: [] };
    into.todoReasons[k] = { statements: cur.statements + v.statements, lines: cur.lines + v.lines, at: [...cur.at, ...(v.at ?? [])] };
  }
  for (const [k, v] of Object.entries(from.todoCategories ?? {})) {
    const cur = into.todoCategories[k] ?? { statements: 0, lines: 0 };
    into.todoCategories[k] = { statements: cur.statements + v.statements, lines: cur.lines + v.lines };
  }
  into.failClosed.push(...(from.failClosed ?? []));
  return into;
}

/** A count record holding the given partial counts. */
export const statsOf = (partial) => mergeInto(ZERO(), partial);
