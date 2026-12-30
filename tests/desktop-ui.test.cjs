const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

// Exercise the shipped renderer and generation-bound handlers without opening a WebView.
test("legacy layout projects native queue and dispatches only its displayed opportunities", () => {
  class Control {
    constructor(tag = "div") {
      this.tag = tag;
      this.children = [];
      this.dataset = {};
      this.events = {};
      this.classList = {toggle() {}};
    }
    addEventListener(name, fn) { this.events[name] = fn; }
    replaceChildren(...items) { this.children = items; }
    append(...items) { this.children.push(...items); }
    querySelectorAll(tag) {
      return this.children.flatMap(child =>
        [ ...(child.tag === tag ? [child] : []), ...child.querySelectorAll(tag) ]);
    }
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
  vm.runInNewContext(source, {window, document: {
    getElementById: el,
    createElement: tag => new Control(tag),
    querySelectorAll: () => { el("site-open").dataset.action = "open_site"; el("jobs").dataset.action = "jobs"; return [el("site-open"), el("jobs")]; },
  }});
  window.ui.render({kind:"pair", connected:false, status:"请先配对设备", can_open:false});
  assert.equal(el("pair").hidden,true);
  const waiting = generation => ({kind:"pair",connected:false,status:"请确认授权",can_open:true,waiting:true,generation});
  window.ui.render(waiting(1));
  assert.equal(el("pair-label").textContent,"等待浏览器授权");
  const staleOpen = el("pair-actions").children[0];
  const staleCancel = el("pair-actions").children[1];
  window.ui.render(waiting(2));
  const beforePair = messages.length;
  staleOpen.events.click(); staleCancel.events.click();
  assert.equal(messages.length,beforePair);
  el("pair-actions").children[0].events.click();
  assert.deepEqual(messages.at(-1),{action:"pair_open",generation:2});
  el("pair-actions").children[1].events.click();
  assert.deepEqual(messages.at(-1),{action:"pair_cancel",generation:2});
  window.ui.render({kind:"pair", connected:true, status:"设备已配对", can_open:false});
  assert.equal(el("connection-status").textContent, "已连接 RivalHub");
  el("site-open").events.click();
  assert.deepEqual(messages.at(-1), {action:"open_site"});

  const one = {id:"row-1",name:"第一场.dem",phase:"selecting",message:"等待选择",retryable:false};
  const two = {id:"row-2",name:"第二场.zip",phase:"waiting",message:"等待处理",retryable:false};
  const pending = {kind:"batch", generation:1, rows:[one,two], active:one.id, busy:false};
  window.ui.render(pending);
  assert.equal(el("task-rows").children.length, 2);
  assert.equal(el("pick").disabled, true);
  window.ui.render({...pending,busy:true});
  assert.equal(el("cancel").disabled,false);
  window.ui.render(pending);

  const preview = (map, generation) => ({
    kind:"preview", file:one.name, map, generation, score:[13,10], selected:null,
    rows:[{label:map, map_id:"map-"+generation, enabled:true}], truncated:false, conflicting_imports:false,
  });
  window.ui.render(preview("Ancient", 4));
  const stale = el("candidates").children[0];
  const staleSkip = el("skip-action").children[0];
  window.ui.render(preview("Nuke", 5));
  assert.equal(el("candidates").children[0].children.at(-1).textContent,"地图编号 map-5");
  const seen = messages.length;
  stale.events.click();
  staleSkip.events.click();
  assert.equal(messages.length, seen);
  el("candidates").children[0].events.click();
  assert.deepEqual(messages.at(-1), {action:"submit", index:0, generation:5});
  window.ui.render(preview("Mirage", 6));
  el("skip-action").children[0].events.click();
  assert.deepEqual(messages.at(-1), {action:"skip", generation:6});

  const a = "a".repeat(64), b = "b".repeat(64);
  const finished = {kind:"batch", generation:2, active:null, busy:false, rows:[
    {...one, phase:"done",job_id:a},
    {...two, phase:"failed",retryable:true},
  ]};
  window.ui.progress({message:"正在上传",cancellable:true});
  window.ui.render(finished);
  assert.equal(el("status").hidden,true);
  assert.equal(el("pick").disabled, false);
  const [inspect,retry] = el("task-rows").querySelectorAll("button");
  inspect.events.click();
  assert.deepEqual(messages.at(-1), {action:"inspect_batch",id:one.id,generation:2});
  retry.events.click();
  assert.deepEqual(messages.at(-1), {action:"retry_batch",id:two.id,generation:2});
  window.ui.render({...finished,generation:3});
  let replaced = messages.length;
  retry.events.click();
  assert.equal(messages.length,replaced);

  window.ui.render({kind:"jobs",generation:20,rows:[[a,"历史任务"]]});
  const oldInspect=el("task-rows").querySelectorAll("button")[0];
  oldInspect.events.click();
  assert.deepEqual(messages.at(-1),{action:"inspect",id:a,generation:20});
  assert.equal(el("jobs-label").textContent,"返回本次任务");
  el("jobs").events.click();
  assert.deepEqual(messages.at(-1),{action:"return_batch"});
  assert.equal(el("queue-label").textContent,"本次任务");
  assert.equal(el("task-rows").children.length,2);
  replaced=messages.length;
  oldInspect.events.click();
  assert.equal(messages.length,replaced);

  const job = (id,generation) => ({kind:"job",id,generation,next:"archive_retry",evidence:"已同步",archive:"待归档"});
  window.ui.render(job(a,9));
  const staleRecovery = el("recover-action").children[0];
  window.ui.render(job(b,10));
  assert.equal(el("active-job").textContent,"任务编号 "+b);
  staleRecovery.events.click();
  assert.equal(messages.length,replaced);
  el("recover-action").children[0].events.click();
  assert.deepEqual(messages.at(-1), {action:"recover",id:b,generation:10});
  window.ui.render(job(a,11));
  window.ui.render(waiting(12));
  assert.equal(el("recover-action").children[0].disabled,true);
  assert.ok(el("task-rows").querySelectorAll("button").every(button=>button.disabled));
});
