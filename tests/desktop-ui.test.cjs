const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

// Exercise the shipped renderer and IPC click handlers without a WebView.
test("recovery and preview submission use the exact displayed opportunity", () => {
  class Control {
    constructor() {
      this.options = [];
      this.selectedIndex = 0;
      this.events = {};
    }
    get value() { return this.options[this.selectedIndex]?.value ?? ""; }
    get selectedOptions() { return [this.options[this.selectedIndex]]; }
    addEventListener(name, fn) { this.events[name] = fn; }
    replaceChildren(...items) { this.options = []; items.forEach(item => this.append(item)); }
    append(item) {
      this.options.push(item);
      item.remove = () => { this.options = this.options.filter(option => option !== item); };
    }
    querySelector() { return this.options.find(item => item.dataset.activeOnly); }
  }
  class Option {
    constructor(label, value) { Object.assign(this, {label, value, dataset:{}}); }
  }
  const controls = new Map();
  const el = id => {
    if (!controls.has(id)) controls.set(id, new Control());
    return controls.get(id);
  };
  const messages = [];
  const window = {
    addEventListener: (_event, fn) => fn(),
    ipc: {postMessage: data => messages.push(JSON.parse(data))},
  };
  const source = fs.readFileSync(path.join(__dirname, "../src/desktop/ui.js"), "utf8");
  vm.runInNewContext(source, {window, Option, document: {getElementById: el, querySelectorAll: () => []}});
  const a = "a".repeat(64);
  const b = "b".repeat(64);
  const row = (id, generation) => ({kind:"job", id, generation, next:"archive_retry", evidence:"synced", archive:"pending"});
  window.ui.render({kind:"jobs", rows:[[a,"first"]]});
  window.ui.render(row(a, 1));
  assert.equal(el("job-list").selectedIndex, 1);
  window.ui.render(row(b, 2));
  assert.equal(el("active-job").title, b);
  assert.equal(el("job-list").selectedOptions[0].label, "任务 bbbbbbbbbbbb");
  el("recover").events.click();
  assert.deepEqual(messages.at(-1), {action:"recover", id:b, generation:2});
  window.ui.render(row(b, 3));
  el("job-list").selectedIndex = 0;
  el("job-list").events.change();
  assert.equal(el("recover").hidden, true);
  assert.deepEqual(messages.at(-1), {action:"clear_job"});
  const count = messages.length;
  el("recover").events.click();
  assert.equal(messages.length, count);

  const preview = (map, generation) => ({
    kind:"preview", map, generation, score:[13,10], selected:0,
    rows:[{label:map, enabled:true}], truncated:false, conflicting_imports:false,
  });
  window.ui.render(preview("Ancient", 4));
  window.ui.render(preview("Nuke", 5));
  assert.equal(el("map-title").textContent, "Nuke · 13:10");
  el("submit").events.click();
  assert.deepEqual(messages.at(-1), {action:"submit", index:0, generation:5});
  const used = messages.length;
  el("submit").events.click();
  assert.equal(messages.length, used);
  window.ui.render(preview("Mirage", 6));
  window.ui.render({kind:"previewExpired"});
  el("submit").events.click();
  assert.equal(messages.length, used);
});
