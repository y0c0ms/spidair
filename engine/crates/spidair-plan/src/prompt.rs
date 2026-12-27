/// System prompt section for plan mode: read-only investigation, then `propose_plan`.
pub const PLAN_PROMPT_SECTION: &str = "\
Plan mode is on. The working tree is read-only.
- Investigate with read, grep, find, ls, web_search, fetch_content and read-only bash commands (ls, cat, rg, git status, git diff, git log).
- Do not edit or write files, and do not run commands that change files or state. Such calls are refused.
- When you know enough, propose a plan with propose_plan (its plan argument: the files to change, the steps, and how to verify).
- The user approves the plan to leave plan mode. If they reject it, revise the plan from their feedback.";
