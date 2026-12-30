Decided by the operator (Manuel), 2026-12-17, as a hard constraint (issue y0c0ms/spidair-private#53). No trade-offs: agents do not question it, do not offer options that break it, and do not present it as a choice.

1. Changing the thinking level (off, minimal, low, medium, high, xhigh, max) in the middle of a session **keeps the prompt cache**: the next request reads the whole cached prefix (`cacheRead` ≥ the previous request's `cacheRead + cacheWrite`, apart from the new turn).
2. The fix may not move the cost elsewhere. Tool loops and the turns after them keep reading their cache as they do today. "Drop prior-turn thinking", which rewrites every tool turn, is ruled out.
3. It holds for **every provider and model**. The only exception is a provider whose API makes it impossible. Such an exception needs:
   - the operator's explicit approval, recorded in this issue;
   - a test that documents the provider's behaviour.

   Until then, a level change on that provider is refused with a message, never applied silently.

   **Exception approved (2026-12-17, #53):** on a provider with no cache-safe level change, a level change asks the user first. The question says the provider cannot change the thinking effort mid-session without re-reading the cached prompt, shows that cost in $, and offers: switch now, compact then switch, or keep the current level. Providers with a native mechanism (Anthropic effort markers, OpenAI `configuration_update`) switch without asking.

   **Busts the engine can predict (operator, 2026-12-17):** a level change on a provider without a cache-safe switch, and the first request of a resumed session after an engine update that changes the fixed request settings, both ask the user first (cost in $; go ahead, compact first, or keep / not yet). A **model switch does not ask**: a new model always starts a new cache, which the user expects. Its warning stays on screen but is **not sent to the agent** as a cache-bust notice; only real, unexpected busts are.

   **Thinking off and on (operator, 2026-12-28):** turning thinking off or on in a session follows the same rule and is no longer refused. Where a model is measured to keep its cache, it switches without a question. Everywhere else (Anthropic: measured, the conversation is written again) the user is asked first, with the cost in $ and the three ways: switch now, compact then switch, keep. Which model is which is in one table, `engine/crates/spidair-provider/src/level_change.rs`, with a test per provider.

4. **Tests of a provider, and cache-stability tests, use that provider's free model while the free quota lasts** (operator, 2026-12-17). The free models are the opencode ones whose id ends in `-free` (console: DeepSeek V4.1 Flash, Flint 1.1, Hy4 flash, Iceman, Jev 1.13, MiMo-V2.6-Flash, Muse Ember 1.1, Nemotron 3.5 Lightning and Super VL, SubQ Savant 1.4, Tidepool Alpha). A paid model is used for such a test only when the provider has no free model, or its free model is refused (record the refusal in the test's notes).

5. **Subagent models (operator, 2026-12-17):** the `subagent` tool carries no list of models in its schema. A spawn checks the model against the live marks in `models.json` and refuses an unmarked one, naming the marked models in the refusal. The agent is not sent the list on every call.
