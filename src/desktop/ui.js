window.addEventListener("DOMContentLoaded", () => {
  "use strict";
  const el = id => document.getElementById(id);
  const send = (action, rest = {}) => window.ipc.postMessage(JSON.stringify({action, ...rest}));
  const text = (id, value) => { el(id).textContent = value; };
  function lock(busy) {
    document.querySelectorAll("button[data-action], select").forEach(control => { control.disabled = busy; });
    el("submit").disabled = busy || el("map").selectedIndex <= 0 || el("map").selectedOptions[0].disabled;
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
  function render(data) {
    text("status", "");
    if (data.kind === "pair") {
      text("pair", data.status);
      el("start").hidden = data.can_open;
      el("open").hidden = !data.can_open;
      el("poll").hidden = !data.can_open;
    } else if (data.kind === "preview") {
      el("selection").hidden = false;
      text("map-title", data.map + " · " + data.score.join(":"));
      options("map", data.rows);
      if (data.selected != null) el("map").selectedIndex = data.selected + 1;
      text("status", data.truncated ? "候选较多，仅展示前 64 项。" :
        data.rows.some(row => row.enabled) ? "" : "暂无可上传的比赛，建议核对网站赛果和首发。");
    } else if (data.kind === "jobs") {
      el("job").hidden = false;
      el("recover").hidden = true;
      options("job-list", data.rows.map(([id, label]) => ({ label: label + " · " + id.slice(0, 10), enabled: true })));
      text("job-note", data.rows.length ? "" : "暂无本地任务。");
    } else if (data.kind === "job") {
      el("job").hidden = false;
      text("job-note", "统计：" + data.evidence + "　归档：" + data.archive);
      const labels = { submit: "提交", resume: "继续处理", archive_retry: "仅补传数据包" };
      el("recover").hidden = !Object.hasOwn(labels, data.next);
      if (!el("recover").hidden) text("recover", labels[data.next]);
      text("status", data.interrupted ? "已取消，可在此查看进度。" :
        ({ review: "请核对当前任务。", pair: "重新配对后查看进度。", wait: "请稍后查看任务。", upgrade: "需要更新上传器。" })[data.next] || "");
    } else if (data.kind === "note") {
      el("selection").hidden = true;
      el("recover").hidden = true;
      text("status", data.text);
    }
    lock(false);
  }
  window.ui = {
    render,
    site(origin) { text("site", origin); },
    progress({message, cancellable}) {
      text("status", message);
      lock(true);
      el("cancel").hidden = !cancellable;
      el("cancel").disabled = !cancellable;
    },
  };
  document.querySelectorAll("button[data-action]").forEach(button => {
    button.addEventListener("click", () => {
      if (["jobs", "pair_start"].includes(button.dataset.action)) el("selection").hidden = true;
      send(button.dataset.action);
    });
  });
  el("map").addEventListener("change", () => lock(false));
  el("job-list").addEventListener("change", () => {
    if (el("job-list").value !== "") send("inspect", {index:Number(el("job-list").value)});
  });
  el("submit").addEventListener("click", () => {
    if (el("map").selectedIndex > 0) {
      el("selection").hidden = true;
      send("submit", {index:Number(el("map").value)});
    }
  });
  send("ready");
});
