import assert from "node:assert/strict";
import test from "node:test";
import { createTopLayerMount } from "../src/ui/components/top_layer.js";

function node(name) {
  const listeners = new Map();
  return {
    name, children: [], parentNode: null, listeners,
    get nextSibling() { return this.parentNode?.children[this.parentNode.children.indexOf(this) + 1] ?? null; },
    insertBefore(child, before) {
      child.parentNode?.children.splice(child.parentNode.children.indexOf(child), 1);
      this.children.splice(before ? this.children.indexOf(before) : this.children.length, 0, child);
      child.parentNode = this;
    },
    append(child) { this.insertBefore(child, null); },
    addEventListener(type, callback) { listeners.set(type, callback); },
    removeEventListener(type, callback) { if (listeners.get(type) === callback) listeners.delete(type); },
  };
}

function setup(options) {
  const body = node("body"), surface = node("surface"), after = node("after"), sheet = node("sheet");
  for (const child of [surface, after, sheet]) body.append(child);
  const open = [];
  const documentRoot = { querySelectorAll: () => open };
  const mount = createTopLayerMount(surface, documentRoot, options);
  return { documentRoot, body, surface, after, sheet, open, mount };
}

test("a surface stays on the page when no modal dialog is open", () => {
  const { body, surface, mount } = setup();
  mount.raise();
  assert.equal(surface.parentNode, body);
  mount.restore();
  assert.equal(body.children[0], surface);
});

test("a surface moves into the open modal dialog and returns to its place", () => {
  const { body, surface, after, sheet, open, mount } = setup();
  open.push(sheet);
  mount.raise();
  mount.raise();
  assert.equal(surface.parentNode, sheet);
  mount.restore();
  assert.deepEqual(body.children, [surface, after, sheet]);
  assert.equal(sheet.listeners.size, 0);
});

test("closing the modal dialog leaves the surface on the page", () => {
  const { body, surface, sheet, open, mount } = setup();
  open.push(sheet);
  mount.raise();
  open.pop();
  sheet.listeners.get("close")();
  assert.equal(surface.parentNode, body);
});

test("a surface follows a newer modal dialog and forwards its cancel request", () => {
  let cancels = 0;
  const { surface, sheet, open, mount } = setup({ onCancel: () => { cancels++; } });
  const second = node("second");
  open.push(sheet);
  mount.raise();
  open.push(second);
  mount.raise();
  assert.equal(surface.parentNode, second);
  assert.equal(sheet.listeners.size, 0);
  second.listeners.get("cancel")();
  assert.equal(cancels, 1);
});

test("the topmost dialog wins over the last one in the document", () => {
  const { documentRoot, surface, sheet, open, mount } = setup();
  open.push(sheet, node("later in the document"));
  documentRoot.elementFromPoint = () => ({ closest: () => sheet });
  mount.raise();
  assert.equal(surface.parentNode, sheet);
});

test("a late close event keeps the surface with a reopened or remaining dialog", () => {
  const { surface, sheet, open, mount } = setup();
  const second = node("second");
  open.push(sheet, second);
  mount.raise();
  second.open = true;
  second.listeners.get("close")();
  assert.equal(surface.parentNode, second);
  second.open = false;
  open.pop();
  second.listeners.get("close")();
  assert.equal(surface.parentNode, sheet);
});
