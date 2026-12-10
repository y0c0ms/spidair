// todo: a task list the agent keeps with the `todo` tool, drawn above the prompt while it has open items.
// State lives in the todo tool results' details, so it follows the session branch: it is back after a restart
// (spidair --continue / /resume) and is correct after /tree or a fork. Pattern from Pi's examples/extensions/todo.ts.
// Pi APIs used: pi.registerTool, pi.registerCommand, ctx.ui.setWidget (placement aboveEditor), session_start,
// session_tree, ctx.sessionManager.getBranch().
import { StringEnum } from "@earendil-works/pi-ai";
import type { ExtensionAPI, ExtensionContext, Theme, ThemeColor } from "@earendil-works/pi-coding-agent";
import { truncateToWidth } from "@earendil-works/pi-tui";
import { Type } from "typebox";
import { applyTodo, CLEAR_ENTRY, EMPTY, listText, stateFromBranch, STATUSES, TODO_TOOL, widgetRows, type TodoParams, type TodoState, type WidgetRow } from "./list.ts";

export { CLEAR_ENTRY, stateFromBranch, TODO_TOOL };

export const TODO_WIDGET = "spidair-todo";
// alt+t, not ctrl+alt+t: Ghostty on Linux (and GNOME) take ctrl+alt+t for a new tab / terminal.
export const TODO_SHORTCUT = "alt+t";

const Params = Type.Object({
  action: StringEnum(["set", "add", "update", "remove", "clear", "list"] as const, {
    description: "set: replace the whole list (use first, with every step). add/update/remove: one item by id. clear: empty it.",
  }),
  items: Type.Optional(
    Type.Array(Type.Object({ text: Type.String(), status: Type.Optional(StringEnum(STATUSES as unknown as ["pending", "in_progress", "done", "blocked"])) }), {
      description: "For set: the full ordered list.",
    }),
  ),
  id: Type.Optional(Type.Number({ description: "Item id for update/remove." })),
  text: Type.Optional(Type.String({ description: "Item text for add, or new text for update." })),
  status: Type.Optional(StringEnum(STATUSES as unknown as ["pending", "in_progress", "done", "blocked"], { description: "New status for add/update." })),
});

function paintRow(theme: Theme, row: WidgetRow, width: number): string {
  const line = row
    .map((s) => {
      const colored = theme.fg(s.tone as ThemeColor, s.text);
      return s.strike ? `\x1b[9m${colored}\x1b[29m` : colored;
    })
    .join("");
  return truncateToWidth(line, width);
}

export default function todo(pi: ExtensionAPI): void {
  let state: TodoState = { ...EMPTY };
  let collapsed = true;
  // Minimal view: only "Todo x/y (alt+t to expand)". Toggled with the shortcut.
  let minimal = false;
  let ctxRef: ExtensionContext | undefined;

  const refresh = () => {
    const ui = ctxRef?.hasUI ? ctxRef.ui : undefined;
    if (!ui) return;
    if (state.items.length === 0) {
      ui.setWidget(TODO_WIDGET, undefined);
      return;
    }
    ui.setWidget(
      TODO_WIDGET,
      (_tui, theme) => ({
        render: (width: number) => [" ", ...widgetRows(state, { collapsed, minimal, key: TODO_SHORTCUT }).map((r) => paintRow(theme, r, width))],
        invalidate() {},
      }),
      { placement: "aboveEditor" },
    );
  };

  const load = (ctx: ExtensionContext) => {
    ctxRef = ctx;
    state = stateFromBranch(ctx.sessionManager.getBranch());
    refresh();
  };
  pi.on("session_start", (_e, ctx) => load(ctx));
  pi.on("session_tree", (_e, ctx) => load(ctx));

  pi.registerTool({
    name: TODO_TOOL,
    label: "Todo",
    description:
      "Keep a visible task list for multi-step work. Call set once with every step when you start, mark one item in_progress while you work on it, and done as soon as it is finished. The user sees the list above the prompt.",
    promptSnippet: "Track multi-step work in a todo list the user can see",
    parameters: Params,
    async execute(_id, params, _signal, _onUpdate, ctx) {
      ctxRef = ctx;
      const r = applyTodo(state, params as TodoParams);
      state = r.state;
      refresh();
      const text = r.error ? r.message : params.action === "list" ? r.message : `${r.message}\n${listText(state)}`;
      return { content: [{ type: "text", text }], details: { state, action: params.action, error: r.error }, isError: Boolean(r.error) };
    },
  });

  pi.registerShortcut(TODO_SHORTCUT, {
    description: "Todo list: toggle the minimal one-line view",
    handler: async (ctx) => {
      ctxRef = ctx;
      minimal = !minimal;
      refresh();
    },
  });

  pi.registerCommand("todo", {
    description: "Todo list: /todo shows it all, /todo collapse|expand sets the widget size, /todo clear empties it",
    getArgumentCompletions: (prefix) =>
      ["collapse", "expand", "clear"].filter((v) => v.startsWith(prefix.trim())).map((v) => ({ value: v, label: v })),
    handler: async (args, ctx) => {
      ctxRef = ctx;
      const arg = args.trim().toLowerCase();
      if (arg === "collapse" || arg === "expand") {
        collapsed = arg === "collapse";
        refresh();
        return;
      }
      if (arg === "clear") {
        // Recorded in the session so the cleared state survives a restart too.
        state = { ...EMPTY };
        pi.appendEntry(CLEAR_ENTRY, {});
        refresh();
        ctx.ui.notify("Todo list cleared.", "info");
        return;
      }
      ctx.ui.notify(listText(state), "info");
    },
  });
}
