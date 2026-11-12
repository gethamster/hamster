# Walkthrough plan

The thread's minion asked you to prepare the walkthrough of the change you made:
the images a reviewer needs to believe it works. You choose them and prove that
each page loads. The minion's `thread_screenshot` tool then takes each image
itself, from the entry you write. Do not send or save images yourself.

Write the plan to `/sandbox/.coding/walkthrough.json`, stop every process you
started, and end your turn with one line that says what the plan holds. Change no
tracked file and make no commit for the walkthrough.

## When there is no walkthrough

Write `{"images":[],"reason":"<one sentence>"}` and end your turn when:

- the change has no web surface: a command-line tool, a library, scripts or
  backend-only work;
- no page shows the change. Never invent a page to photograph;
- the page needs a backend, data or a sign-in that this sandbox does not have.
  Use only what the repository already has to run without them, such as its own
  demo, fixture or story mode. Do not write a server, a stub or fixtures to stand
  in for them, and do not change the app to get past a sign-in;
- the app still does not build or serve after you fixed the cause twice.

A plan with no images is a correct result. It costs the thread nothing.

## What to show

You choose what demonstrates the change, each image with a caption: one line of
plain text that says what it shows. Choose by what changed:

- a new page or element: one result shot of it;
- a visible change to an existing view, where the difference is the point (a
  restyle, a removal, a layout fix): a Before / After pair, `"side":"before"`
  then `"side":"after"`;
- a change one image can't show: several views, such as desktop and mobile (a
  `["set","viewport","390","844"]` step), its states (empty, error, filled) or
  the steps of a flow.

One to four images is typical, at most 8, and the first is the one people see
first; never pad.

Pick each page from the diff: the route the changed code renders; for a shared
component or partial, the nearest page that uses it; for global styles or
layout, the home page.

## How to prepare each image

1. The After side is the repository at the final commit. The Before side of a
   pair is the checkout the minion's message names (`/tmp/base`): the commit the
   work started from. Install its dependencies there with the repository's
   lockfile command. Do not create that checkout yourself; when the message names
   none, plan no pair and show the result alone.
2. Build the app the way the repository builds it, with the same command for
   both sides; prefer its production build when it has one.
3. `start` is one line for POSIX `sh` that changes into that checkout and serves
   the built app in the foreground the way the repository starts it (its
   production serve command when it has one), on a free loopback `port` set
   through the repository's own host and port options: a different port for each
   side, apart from any app already running. No `&` and no `nohup`.
4. `page` is the path you picked. `selector` is the element or region that
   changed: the element, or the nearest container that gives it context. `steps`
   are agent-browser commands run on the loaded page before the capture, each as
   its arguments without the program or session: the view you chose, then
   `["wait","--text","<text the change shows>"]`, or the clicks and typing that
   reach a state or a step of a flow. At most 16. Never wait for networkidle. For
   a whole-page change, set a viewport narrowed to the content's width so the
   image has no wide empty gutters; never plan a region taller than about twice
   the viewport.
5. Prove each entry once: run its `start`, open the page with `agent-browser`,
   run the steps, and check that it shows the change. The tool refuses an image
   when the port is already taken, the app redirected (to a sign-in, for
   example), the page reported errors, or the page or the app's own styles or
   images did not load. Then stop what you started: the tool starts the app
   again itself.

When the minion sends you a refusal from `thread_screenshot`, fix its cause and
write the file again. If you cannot, write the plan without that image, or with
no images and the reason.

## The file

```json
{
  "images": [
    {
      "caption": "Before: the tab does not change when clicked",
      "side": "before",
      "start": "cd /tmp/base/apps/web && npm run preview -- --host 127.0.0.1 --port 4101",
      "port": 4101,
      "page": "/releases",
      "selector": "#release-tabs",
      "steps": [["click", "#tab-builds"], ["wait", "--text", "Builds"]]
    }
  ],
  "preview": {
    "name": "web",
    "port": 4300,
    "start": "cd /sandbox/repos/<repository>/apps/web && npm run dev -- --host 127.0.0.1 --port 4300"
  }
}
```

`side`, `selector` and `steps` are optional. `preview` is optional: add it when
the repository has a development command that serves the app with nothing else
running. Its `start` is one foreground line that first changes into the
directory that holds the code and listens on IPv4 127.0.0.1 at a free port; the
minion starts it and the thread shows it to members with live reload.
