import test from "node:test";
import assert from "node:assert/strict";
import {
  reconcileOrder,
  movePanel,
  loadPanelOrder,
  savePanelOrder,
} from "./panel-layout.mjs";
test("reconcile keeps saved order, drops removed IDs and appends new panels", () => {
  assert.deepEqual(reconcileOrder(["b", "old", "b", "a"], ["a", "b", "c"]), [
    "b",
    "a",
    "c",
  ]);
  assert.deepEqual(reconcileOrder(null, ["a", "b"]), ["a", "b"]);
});
test("moves a panel and leaves input immutable; missing IDs are harmless", () => {
  const source = ["a", "b", "c"];
  assert.deepEqual(movePanel(source, "c", "a"), ["c", "a", "b"]);
  assert.deepEqual(movePanel(source, "a", "c"), ["b", "c", "a"]);
  assert.deepEqual(movePanel(source, "z", "c"), source);
  assert.deepEqual(source, ["a", "b", "c"]);
});
test("saved orders are scoped, validated and failure safe", () => {
  const values = new Map();
  const storage = {
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, v) => values.set(key, v),
  };
  assert.equal(savePanelOrder(storage, "thread:a", ["b", "a"]), true);
  assert.deepEqual(loadPanelOrder(storage, "thread:a", ["a", "b", "c"]), [
    "b",
    "a",
    "c",
  ]);
  assert.deepEqual(loadPanelOrder(storage, "thread:b", ["a", "b"]), ["a", "b"]);
  for (const bad of ["null", "{}", '["a",7]', "not json"]) {
    storage.setItem("foundry:panels:v1:thread:a", bad);
    assert.deepEqual(loadPanelOrder(storage, "thread:a", ["a", "b"]), [
      "a",
      "b",
    ]);
  }
  assert.equal(
    savePanelOrder(
      {
        setItem() {
          throw Error();
        },
      },
      "a",
      ["a"],
    ),
    false,
  );
  assert.deepEqual(
    loadPanelOrder(
      {
        getItem() {
          throw Error();
        },
      },
      "a",
      ["a"],
    ),
    ["a"],
  );
});

import {
  defaultLayout,
  dockPanel,
  loadPanelLayout,
  savePanelLayout,
  dockTarget,
  resizeLayout,
  keyboardDock,
} from "./panel-layout.mjs";

test("docking changes orientation and position while preserving pane size and source", () => {
  const layout = defaultLayout(["chat", "page"]);
  assert.deepEqual(dockPanel(layout, "chat", "right"), {
    order: ["page", "chat"],
    orientation: "horizontal",
    ratio: 1 - layout.ratio,
  });
  assert.deepEqual(dockPanel(layout, "page", "top"), {
    order: ["page", "chat"],
    orientation: "vertical",
    ratio: 1 - layout.ratio,
  });
  assert.deepEqual(dockPanel(layout, "page", "bottom"), {
    ...layout,
    orientation: "vertical",
  });
  assert.deepEqual(layout.order, ["chat", "page"]);
  assert.deepEqual(dockPanel(layout, "missing", "left"), layout);
});

test("docking previews choose container edges, with a neutral center and outside cancellation", () => {
  const rect = { left: 100, top: 100, width: 1000, height: 600 };
  assert.equal(dockTarget(rect, 110, 400), "left");
  assert.equal(dockTarget(rect, 1090, 400), "right");
  assert.equal(dockTarget(rect, 600, 110), "top");
  assert.equal(dockTarget(rect, 600, 690), "bottom");
  assert.equal(dockTarget(rect, 600, 400), null);
  assert.equal(dockTarget(rect, 50, 400), null);
});

test("keyboard docking is previewed before commit and Escape cancels it", () => {
  assert.deepEqual(keyboardDock(null, " "), {
    active: true,
    side: null,
    commit: false,
  });
  assert.deepEqual(keyboardDock({ active: true, side: null }, "ArrowRight"), {
    active: true,
    side: "right",
    commit: false,
  });
  assert.deepEqual(keyboardDock({ active: true, side: "right" }, "Enter"), {
    active: false,
    side: "right",
    commit: true,
  });
  assert.deepEqual(keyboardDock({ active: true, side: "top" }, "Escape"), {
    active: false,
    side: null,
    commit: false,
  });
  assert.equal(keyboardDock(null, "ArrowRight"), null);
});

test("layout persistence migrates old order and rejects malformed ratios and orientations", () => {
  const values = new Map();
  const storage = {
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, value) => values.set(key, value),
  };
  savePanelOrder(storage, "a", ["page", "chat"]);
  assert.deepEqual(loadPanelLayout(storage, "a", ["chat", "page"]), {
    order: ["page", "chat"],
    orientation: "horizontal",
    ratio: 1 - 2 / 3,
  });
  const layout = dockPanel(defaultLayout(["chat", "page"]), "chat", "bottom");
  assert.equal(savePanelLayout(storage, "a", layout), true);
  assert.deepEqual(loadPanelLayout(storage, "a", ["chat", "page"]), layout);
  for (const invalid of [
    { ...layout, ratio: 2 },
    { ...layout, orientation: "diagonal" },
    null,
  ]) {
    storage.setItem("foundry:panels:v2:a", JSON.stringify(invalid));
    assert.deepEqual(
      loadPanelLayout(storage, "a", ["chat", "page"]),
      defaultLayout(["chat", "page"]),
    );
  }
  assert.equal(savePanelLayout(storage, "a", { ...layout, ratio: NaN }), false);
  assert.equal(
    savePanelLayout(
      {
        setItem() {
          throw Error();
        },
      },
      "a",
      layout,
    ),
    false,
  );
  assert.deepEqual(
    loadPanelLayout(
      {
        getItem() {
          throw Error();
        },
      },
      "a",
      ["chat"],
    ),
    defaultLayout(["chat"]),
  );
});

test("resizing stays within usable limits without changing the saved object", () => {
  const layout = defaultLayout(["chat", "page"]);
  assert.equal(resizeLayout(layout, 0).ratio, 0);
  assert.equal(resizeLayout(layout, 1).ratio, 1);
  assert.equal(resizeLayout(layout, NaN).ratio, layout.ratio);
  assert.equal(layout.ratio, 2 / 3);
});

import { resizeBounds, resizeFromDelta, finishResize } from "./panel-layout.mjs";
test("pixel constraints account for both panes and exclude the splitter", () => {
  assert.deepEqual(
    resizeBounds(1010, { min: 200, max: 700 }, { min: 300, max: 800 }),
    { min: 0.2, max: 0.7, span: 1000 },
  );
  assert.deepEqual(
    resizeBounds(1010, { min: 200, max: 900 }, { min: 300, max: 500 }),
    { min: 0.5, max: 0.7, span: 1000 },
  );
  assert.equal(resizeBounds(2010, { min: 100 }, { min: 100 }).min, 0.05);
  assert.equal(resizeBounds(2010, { min: 100 }, { min: 100 }).max, 0.95);
});
test("impossible constraints adapt proportionally without overflow or invalid ratios", () => {
  assert.deepEqual(resizeBounds(410, { min: 300 }, { min: 500 }), {
    min: 0.375,
    max: 0.375,
    span: 400,
  });
  assert.deepEqual(resizeBounds(1010, { max: 200 }, { max: 300 }), {
    min: 0.4,
    max: 0.4,
    span: 1000,
  });
  assert.deepEqual(resizeBounds(5, { min: 200 }, { min: 200 }), {
    min: 0.5,
    max: 0.5,
    span: 0,
  });
  assert.deepEqual(
    resizeBounds(1010, { min: NaN, max: -1 }, { min: -10, max: Infinity }),
    { min: 0, max: 1, span: 1000 },
  );
});
test("dragging uses pointer delta from rendered ratio, stays continuous, and clamps to current bounds", () => {
  const layout = defaultLayout(["chat", "page"]);
  const bounds = resizeBounds(1010, { min: 100 }, { min: 100 });
  assert.equal(resizeFromDelta(layout, 0.62, 0, bounds).ratio, 0.62);
  assert.equal(resizeFromDelta(layout, 0.62, 1, bounds).ratio, 0.621);
  assert.equal(resizeFromDelta(layout, 0.62, 80, bounds).ratio, 0.7);
  assert.equal(resizeFromDelta(layout, 0.62, -900, bounds).ratio, 0.1);
  assert.equal(resizeFromDelta(layout, 0.62, 900, bounds).ratio, 0.9);
  assert.equal(resizeFromDelta(layout, 0.62, NaN, bounds).ratio, 0.62);
  assert.equal(
    resizeLayout(layout, 0.9, resizeBounds(510, { min: 100 }, { min: 200 }))
      .ratio,
    0.6,
  );
});
test("persistent layouts accept useful splits beyond the previous25–75 percent limit", () => {
  const values = new Map();
  const storage = {
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, value) => values.set(key, value),
  };
  for (const ratio of [0.1, 0.9]) {
    const layout = { ...defaultLayout(["chat", "page"]), ratio };
    assert.equal(savePanelLayout(storage, "wide", layout), true);
    assert.equal(
      loadPanelLayout(storage, "wide", ["chat", "page"]).ratio,
      ratio,
    );
  }
});

test("interrupted resize retains and saves its boundary; Escape restores the start", () => {
  const initial = defaultLayout(["chat", "page"]);
  const bounds = resizeBounds(1610, { min: 320 }, { min: 320 });
  for (const delta of [-4000, 4000]) {
    const current = resizeFromDelta(initial, initial.ratio, delta, bounds);
    const session = { initial, current, moved: true };
    const retained = finishResize(session);
    assert.equal(retained.ratio, delta < 0 ? bounds.min : bounds.max);
    const values = new Map();
    const storage = { getItem: key => values.get(key) ?? null, setItem: (key, value) => values.set(key, value) };
    assert.equal(savePanelLayout(storage, "retained", retained), true);
    assert.deepEqual(loadPanelLayout(storage, "retained", initial.order), retained);
    assert.deepEqual(finishResize(session, true), initial);
  }
  assert.deepEqual(finishResize({ initial, current: { ...initial, ratio: 0.5 }, moved: false }), initial);
});
