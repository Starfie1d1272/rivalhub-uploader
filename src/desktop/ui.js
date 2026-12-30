window.addEventListener("DOMContentLoaded", () => {
  "use strict";
  let activeJob = null;
  let activePreview = null;
  let jobIds = [];
  const el = id => document.getElementById(id);
  const send = (action, rest = {}) => window.ipc.postMessage(JSON.stringify({action, ...rest}));
  const text = (id, value) => { el(id).textContent = value; };
  function lock(busy) {
    document.querySelectorAll("button[data-action], #recover, select").forEach(control => { control.disabled = busy; });
    el("submit").disabled = busy || activePreview == null || el("map").selectedIndex <= 0 || el("map").selectedOptions[0].disabled;
    el("busy").hidden = el("cancel").hidden = !busy;
  }
  function options(id, rows) {
    el(id).replaceChildren(new Option("请选择…", ""), ...rows.map((row, i) => {
      const option = new Option(row.label, String(i));
      option.disabled = !row.enabled;
      return option;
    }));
    el(id).selectedIndex = 0;
  }
  function forgetPreview() {
    activePreview = null;
    el("selection").hidden = true;
  }
  function forgetJob(resetSelection = true) {
    activeJob = null;
    el("recover").hidden = true;
    el("active-job").hidden = true;
    text("job-note", "");
    if (resetSelection) el("job-list").selectedIndex = 0;
  }
  function setJob(data) {
    el("job-list").querySelector("[data-active-only]")?.remove();
    const index = jobIds.indexOf(data.id);
    const label = "任务 " + data.id.slice(0, 12);
    if (index >= 0) {
      el("job-list").selectedIndex = index + 1;
    } else {
      const row = new Option(label, "");
      row.disabled = true;
      row.dataset.activeOnly = "true";
      el("job-list").append(row);
      el("job-list").selectedIndex = el("job-list").options.length - 1;
    }
    text("active-job", label);
    el("active-job").title = data.id;
    el("active-job").hidden = false;
    activeJob = {id:data.id, generation:data.generation};
  }
  function render(data) {
    text("status", "");
    if (data.kind === "pair") {
      text("pair", data.status);
      el("start").hidden = data.can_open;
      el("open").hidden = !data.can_open;
      el("poll").hidden = !data.can_open;
    } else if (data.kind === "preview") {
      activePreview = data.generation;
      el("selection").hidden = false;
      text("map-title", data.map + " · " + data.score.join(":"));
      options("map", data.rows);
      if (data.selected != null) el("map").selectedIndex = data.selected + 1;
      text("status", data.conflicting_imports ? "多个网站记录关联同一份 Demo，请先核对导入。" : data.truncated ? "候选较多，优先展示前 64 项可用选择和线索。" :
        data.rows.some(row => row.enabled) ? "" : "暂无可上传的比赛，建议核对网站赛果和首发。");
    } else if (data.kind === "jobs") {
      el("job").hidden = false;
      forgetJob();
      jobIds = data.rows.map(row => row[0]);
      options("job-list", data.rows.map(([id, label]) => ({ label: label + " · " + id.slice(0, 10), enabled: true })));
      text("job-note", data.rows.length ? "" : "暂无本地任务。");
    } else if (data.kind === "job") {
      el("job").hidden = false;
      setJob(data);
      text("job-note", "统计：" + data.evidence + "　归档：" + data.archive);
      const labels = { submit: "提交", resume: "继续处理", archive_retry: "仅补传数据包" };
      el("recover").hidden = !Object.hasOwn(labels, data.next);
      if (!el("recover").hidden) text("recover", labels[data.next]);
      text("status", data.notice || (data.interrupted ? "已取消，可在此查看进度。" :
        ({ review: "请核对当前任务。", pair: "重新配对后查看进度。", wait: "请稍后查看任务。", upgrade: "需要更新上传器。" })[data.next] || ""));
    } else if (data.kind === "previewExpired") {
      forgetPreview();
      text("status", "预览已过期，请重新选择文件。");
    } else if (data.kind === "note") {
      forgetPreview();
      forgetJob();
      text("status", data.text);
    }
    lock(false);
  }
  window.ui = {
    render,
    site(origin) { text("site", origin); },
    status(message) { text("status", message); },
    clearJob() { forgetJob(); },
    clearPreview() { forgetPreview(); },
    progress({message, cancellable}) {
      text("status", message);
      lock(true);
      el("cancel").hidden = !cancellable;
      el("cancel").disabled = !cancellable;
    },
  };
  document.querySelectorAll("button[data-action]").forEach(button => {
    button.addEventListener("click", () => {
      if (["jobs", "pair_start", "pair_poll", "cancel"].includes(button.dataset.action)) forgetPreview();
      if (["jobs", "pair_start", "pair_poll"].includes(button.dataset.action)) forgetJob();
      send(button.dataset.action);
    });
  });
  el("map").addEventListener("change", () => lock(false));
  el("job-list").addEventListener("change", () => {
    forgetJob(false);
    if (el("job-list").value !== "") send("inspect", {index:Number(el("job-list").value)});
    else send("clear_job");
  });
  el("recover").addEventListener("click", () => {
    if (!activeJob) return;
    const context = activeJob;
    forgetJob(false);
    send("recover", context);
  });
  el("submit").addEventListener("click", () => {
    if (activePreview != null && el("map").selectedIndex > 0) {
      const selection = {index:Number(el("map").value), generation:activePreview};
      forgetPreview();
      forgetJob();
      send("submit", selection);
    }
  });
  send("ready");
});
