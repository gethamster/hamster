---
name: user-messages
description: >-
  Use when writing or changing text that tells a person or an agent that
  something failed, changed state, or needs action: UI errors, empty and status
  states, HTTP error bodies, MCP error recovery text, tool results, notifications,
  and agent replies about a failure. Say what happened and the one step the
  reader can take, in short ASD-STE100 sentences.
metadata:
  audience: "contributors"
---

# User messages

A message has one job: the reader knows what to do next without help.

## Shape

```text
Error:  <What happened>. <What to do>.
Status: <What is true now>. <What happens next, or what you must do>.
```

Add a third part only when it helps recovery: a link, a field name, or an
operation reference that support can trace.

## Choose the next step

Use the first one that the code proves. Do not invent a step for a cause you
cannot confirm.

1. The system fixes it. Retry, poll, or reconnect, then say nothing.
2. The reader fixes it. Name the exact button, page, or field as the UI labels it.
3. Someone else fixes it. Name the role: "Ask an organization admin."
4. Nobody can fix it now. "Try again in a few minutes." Use this only for
   transient failures.

Write "Try again" only when a retry can succeed: offline, a timeout, a 502,
503, or 504, or after the reader fixes the cause. A 4xx, a 500, or a client bug
fails the same way twice. For those, name the fix, or write "Refresh the page."
Decide transient once, where the error is classified. Do not guess it per message.

## Write it

- One idea per sentence. 20 words or fewer per sentence.
- Active voice, present tense. "Studio can’t find this project," not "Project not found."
- Use the term the UI shows. Use one verb for one action everywhere.
- Name the value that failed: "`acme_web` has an underscore. Use letters, digits, and hyphens."
- No "please", "sorry", "oops", "unfortunately", "successfully", or "invalid".
- No blame. "That code expired," not "You entered an expired code."
- No humor.

## Keep internals out of human text

Human text never shows an enum, a type name, a table name, or a stack trace.
Put machine data in machine fields. One exception: a generic server failure
may end with its HTTP status in parentheses, "(503)", so support can trace it.

- Log the raw error on the server. Send a written message to the client.
- Do not format an upstream error (`{err}`, `{:?}`, `error.message`) into the text.
- A browser engine error (TypeError, SyntaxError) gets a generic line with a next step.

## Messages for agents

An agent reads the message and often relays it word for word. Write it so the
agent can act and the person can read it.

- `code`: stable, machine-readable. Never change a published code.
- `retryable`: true only when the same call can succeed later.
- `recovery`: the exact next call (`read source`), or the sentence to tell the person.
- `detail`: one human sentence the agent can relay as written.
- Give valid options when the input was wrong: "Use one of: claude, codex."

An agent that relays a failure:

1. Acts on `code` first. Retries once when `retryable` is true.
2. Sends one sentence when it cannot fix the failure: what happened, then the step.
3. Never pastes JSON, a code, an HTTP status, or a stack trace.
4. Explains the cause only when the fix needs it.

## Status messages

- Say the state, not the work: "Your instance is ready," not "Provisioning completed successfully."
- Say what happens next and when, if the reader waits: "This takes about 3 minutes."
- Say nothing for a routine success the screen already shows.

## Before you change a published string

Agents and docs quote some messages and match on them. Search before you edit:

```sh
git grep -n "<old text>"            # this repository
grep -rn "<old text>" ../oss-website/static
```

Change the quotes in the same delivery. A changed agent skill bumps its version.

## Examples

| Before | After |
| --- | --- |
| Request failed (403) | You don’t have access to this. Ask an organization admin for access. |
| Agent execution failed. | The agent stopped before it finished. Send your message again. |
| Agent stream unavailable (502) | Live updates are unavailable. Reload the page to reconnect. |
| Invalid slug | `Acme_Web` has an uppercase letter and an underscore. Use lowercase letters, digits, and hyphens. |
| Error: upstream_unavailable | Hamster can’t reach the instance service. Try again in a few minutes. |

## Check

Read the message as a person who joins with no context. Do they know what
to do next? If not, rewrite the second sentence.
