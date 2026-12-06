# Command guidance

## Workflow questions

Give advice without executing commands; the menu below is only for bare invocations. Consult relevant command references as needed for prerequisites and scope. If the user also requests execution, follow that request.

## No-argument routing: the context-aware menu

Read this when the user invokes `$impeccable` with no argument. They are asking "what should I do?" Make the menu context-aware instead of static.

Look at what the session already knows (the changed files, the screen in question, any earlier critique), then lead with the **2-3 highest-value next commands**, each with a one-line reason pulled from the signals, followed by the full menu (the Commands table in SKILL.md, grouped by category). **Never auto-run a command; the recommendation is a suggestion the user confirms.**

Reason over what you see; there is no score to obey:

- No critique of the surface yet → offering `critique <surface>` is a strong default.
- An earlier critique with a low score or P0/P1 issues → `polish`.
- Changed files pointing at one surface → scope `audit` or `polish` to those files specifically, naming them.
- Otherwise group by intent (build new / improve what's there), tailored to the current surface.

Fold what you see in the changed markup and styles into your picks: many quality or contrast problems → `audit` or `polish`; a specific habit from the craft floor's Refuse list → the matching command (gradient text or eyebrows → `quieter` / `typeset`, and so on).

Keep it to 2-3 pointed picks with the exact command to type. The menu stays the fallback; the recommendation is the lede.
