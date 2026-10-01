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
  assert.equal(resizeLayout(layout, 0).ratio, 0.25);
  assert.equal(resizeLayout(layout, 1).ratio, 0.75);
  assert.equal(resizeLayout(layout, NaN).ratio, layout.ratio);
  assert.equal(layout.ratio, 2 / 3);
});
