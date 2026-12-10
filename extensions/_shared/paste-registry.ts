// The text of each paste the prompt editor took in, for the input handler (extensions/paste-file).
// Pi's editor turns a big paste into a marker and expands it at submit, before the input event, so the handler gets
// one flat string and cannot tell which lines were pasted. The editor (status-line frame-editor.ts) records each paste
// here, as the editor inserts it. At submit the paste set moves to `submitted`, and the input handler takes it.
//
// The registry lives on globalThis because the editor (status-line) and the input handler (paste-file) are two
// extensions loaded separately. A module import would not guarantee one shared instance (as image-placeholders.ts).

const REGISTRY_KEY = Symbol.for("spidair.pastes");

interface Pastes {
  // Pastes since the last submit.
  live: string[];
  // The pastes of the prompt just submitted, until the input handler takes them.
  submitted: string[];
}

function registry(): Pastes {
  const g = globalThis as unknown as Record<symbol, Pastes | undefined>;
  let r = g[REGISTRY_KEY];
  if (!r) {
    r = { live: [], submitted: [] };
    g[REGISTRY_KEY] = r;
  }
  return r;
}

// The text the editor puts in the prompt for a paste (pi-tui editor handlePaste): line endings become \n, a tab
// becomes four spaces, and other control characters are dropped. The block is matched in the prompt in this form.
export function insertedForm(pasted: string): string {
  return pasted.replace(/\r\n?/g, "\n").replace(/\t/g, "    ").replace(/[\x00-\x09\x0b-\x1f]/g, "");
}

export function recordPaste(pasted: string): void {
  const text = insertedForm(pasted);
  if (text.length > 0) registry().live.push(text);
}

// Called on every submit the editor forwards. The pastes of this prompt become the submitted set.
export function submitPastes(): void {
  const r = registry();
  r.submitted = r.live;
  r.live = [];
}

// The pastes of the submitted prompt, in the order they were recorded. The set is emptied.
export function takeSubmittedPastes(): string[] {
  const r = registry();
  const taken = r.submitted;
  r.submitted = [];
  return taken;
}

// Drops every recorded paste, for a submit that does not reach the input handler and a new session.
export function clearPastes(): void {
  const r = registry();
  r.live = [];
  r.submitted = [];
}
