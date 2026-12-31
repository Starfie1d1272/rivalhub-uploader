window.addEventListener("DOMContentLoaded", () => {
  "use strict";
  const el = id => document.getElementById(id);
  const text = (id, value) => { el(id).textContent = value; };
  const send = (action, rest = {}) => window.ipc.postMessage(JSON.stringify({action, ...rest}));
  const labels = {
    waiting: "等待", parsing: "解析", matching: "匹配", selecting: "选择比赛",
    uploading: "上传", done: "已完成", needs_attention: "需要处理",
    unconfirmed: "待确认", failed: "失败", cancelled: "已取消", skipped: "已跳过",
  };
  let connected = false, busy = false, cancellable = false;
  let preview = null, job = null, batch = null, history = null, pairing = null;

  function status(message) {
    text("status", message || "");
    el("status").hidden = !message;
  }
  function selectionClosed() {
    preview = null;
    el("selection").hidden = true;
    el("candidates").replaceChildren();
    el("skip-action").replaceChildren();
  }
  function jobClosed() {
    job = null;
    el("active-detail").hidden = true;
    el("recover-action").replaceChildren();
  }
  function activeBatch() {
    return batch?.active != null;
  }
  function lock() {
    const batchActive = activeBatch();
    el("pick").disabled = busy || batchActive || !!pairing || !connected;
    el("start").disabled = el("repair").disabled = el("site-open").disabled = busy || batchActive || !!pairing;
    for (const button of el("pair-actions").querySelectorAll("button")) button.disabled = busy;
    el("jobs").disabled = busy || batchActive || !!pairing;
    for (const button of el("recover-action").querySelectorAll("button")) button.disabled = busy || batchActive || !!pairing;
    for (const button of el("skip-action").querySelectorAll("button")) button.disabled = busy;
    el("cancel").hidden = !cancellable && !batchActive;
    el("cancel").disabled = busy && !cancellable;
    el("busy").hidden = !(busy || batchActive);
    el("file-icon").hidden = busy || batchActive;
    text("pick-label", busy || batchActive ? "正在处理队列" : "选择 Demo");
    if (preview) {
      for (const button of el("candidates").querySelectorAll("button")) {
        button.disabled = busy || button.dataset.enabled !== "true";
      }
    }
    for (const button of el("task-rows").querySelectorAll("button")) {
      button.disabled = busy || batchActive || !!pairing;
    }
  }
  function node(tag, value, className) {
    const item = document.createElement(tag);
    if (value != null) item.textContent = value;
    if (className) item.className = className;
    return item;
  }
  function actionButton(label, action) {
    const button = node("button", label, "text-button");
    button.addEventListener("click", action);
    return button;
  }
  function renderTable() {
    const rows = history?.rows ?? batch?.rows ?? [];
    const isHistory = history !== null;
    text("queue-label", isHistory ? "本地任务" : "本次任务");
    text("jobs-label", isHistory ? "返回本次任务" : "查看本地任务");
    text("queue-count", String(rows.length));
    text("queue-summary", rows.length
      ? isHistory ? rows.length + " 项任务" : rows.filter(row => row.phase === "done").length + " 场已完成"
      : isHistory ? "暂无本地任务" : "还没有选择文件");
    text("empty-title", isHistory ? "暂无本地任务" : connected ? "暂无上传任务" : "请先连接 RivalHub");
    el("empty").hidden = rows.length > 0;
    el("task-table").hidden = !rows.length;
    const items = rows.map(row => {
      const tr = node("tr");
      const name = node("td"), phase = node("td"), result = node("td");
      name.append(node("strong", isHistory ? row[1] : row.name, "filename"));
      if (isHistory) {
        name.append(node("small", row[0], "diagnostic"));
        phase.append(node("span", "已保存", "badge"));
        const generation = history.generation;
        result.append(actionButton("查看回执", () => {
          if (history?.generation !== generation || busy || activeBatch() || pairing) return;
          jobClosed();
          send("inspect", {id:row[0], generation});
        }));
      } else {
        name.append(node("p", row.match || "等待识别队伍和地图"));
        name.append(node("small", row.job_id ? "任务编号 " + row.job_id : "本次编号 " + row.id, "diagnostic"));
        const badge = row.phase === "unconfirmed" ? "needs_attention" : row.phase;
        phase.append(node("span", labels[row.phase] || row.phase, "badge " + badge));
        result.append(node("p", row.message || (row.phase === "waiting" ? "等待处理" : ""), row.phase === "failed" ? "action" : "result"));
        const generation = batch.generation;
        const allowed = () => batch?.generation === generation && !busy && !activeBatch() && !pairing;
        if (row.job_id) {
          result.append(actionButton("查看回执", () => {
            if (!allowed()) return;
            jobClosed();
            send("inspect_batch", {id:row.id, generation});
          }));
        } else if (row.retryable) {
          result.append(actionButton("重试此项", () => {
            if (!allowed()) return;
            jobClosed();
            send("retry_batch", {id:row.id, generation});
          }));
        }
      }
      tr.append(name, phase, result);
      return tr;
    });
    el("task-rows").replaceChildren(...items);
    lock();
  }
  function render(data) {
    if (data.kind === "batch") {
      batch = data;
      status("");
      if (data.active != null) history = null;
      if (typeof data.busy === "boolean") {
        busy = data.busy;
        cancellable = busy && activeBatch();
      }
      renderTable();
      return;
    }
    busy = false;
    cancellable = false;
    status("");
    if (data.kind === "pair") {
      connected = Boolean(data.connected ?? (data.status === "设备已配对"));
      el("connection").classList.toggle("online", connected);
      text("connection-status", connected ? "已连接 RivalHub" : "尚未连接");
      el("step-connect").className = connected ? "complete" : "current";
      el("step-one").hidden = connected;
      el("step-check").hidden = !connected;
      el("step-select").className = connected ? "current" : "";
      el("connected").hidden = el("repair").hidden = el("site-open").hidden = !connected;
      el("connect-form").hidden = connected;
      text("pair", data.status);
      el("pair").hidden = connected || (!data.can_open && ["请配对设备","请先配对设备"].includes(data.status));
      pairing = data.waiting ? {generation:data.generation} : null;
      text("pair-label", pairing ? "等待浏览器授权" : "连接 RivalHub");
      el("pair-link-icon").hidden = !!pairing;
      el("pair-spinner").hidden = !pairing;
      el("pair-actions").replaceChildren();
      if (pairing) {
        const generation = pairing.generation;
        el("pair-actions").append(
          actionButton("重新打开授权页面", () => {
            if (pairing?.generation === generation && !busy) send("pair_open", {generation});
          }),
          actionButton("取消等待", () => {
            if (pairing?.generation !== generation || busy) return;
            pairing = null;
            el("pair-actions").replaceChildren();
            send("pair_cancel", {generation});
          })
        );
      }
      renderTable();
    } else if (data.kind === "preview") {
      const generation = data.generation;
      preview = {generation};
      el("selection").hidden = false;
      text("choice-file", data.file || batch?.rows.find(row => row.id === batch.active)?.name || data.map + " · " + data.score.join(" : "));
      const items = data.rows.map((row, index) => {
        const button = node("button");
        button.dataset.enabled = String(row.enabled);
        button.disabled = !row.enabled;
        button.append(node("strong", row.teams || row.label));
        if (row.detail) button.append(node("span", row.detail));
        const identity = [row.date, row.map_id ? "地图编号 " + row.map_id : ""].filter(Boolean).join(" · ");
        if (identity) button.append(node("small", identity));
        if (data.selected === index && row.enabled) button.autofocus = true;
        button.addEventListener("click", () => {
          if (preview?.generation !== generation || busy || !row.enabled) return;
          selectionClosed();
          jobClosed();
          send("submit", {index, generation});
        });
        return button;
      });
      el("candidates").replaceChildren(...items);
      const message = data.conflicting_imports ? "多个网站记录关联同一份 Demo，请先核对导入。" :
        data.truncated ? "候选较多，优先展示前 64 项可用选择和线索。" :
        data.rows.some(row => row.enabled) ? "" : "暂无可上传的比赛，建议核对网站赛果和首发。";
      text("choice-notice", message);
      el("choice-notice").hidden = !message;
      if (batch) {
        const skip = actionButton("跳过此项，继续下一场", () => {
          if (preview?.generation !== generation || busy) return;
          selectionClosed();
          send("skip", {generation});
        });
        skip.className = "secondary";
        el("skip-action").replaceChildren(skip);
      }
    } else if (data.kind === "jobs") {
      jobClosed();
      history = {generation:data.generation, rows:data.rows};
      renderTable();
    } else if (data.kind === "job") {
      job = {id:data.id, generation:data.generation};
      el("active-detail").hidden = false;
      text("active-job", "任务编号 " + data.id);
      text("job-note", "统计：" + data.evidence + "　归档：" + data.archive);
      const choices = {submit: "提交", resume: "继续处理", archive_retry: "补传数据包"};
      el("recover-action").replaceChildren();
      if (Object.hasOwn(choices, data.next)) {
        const context = job;
        el("recover-action").append(actionButton(choices[data.next], () => {
          if (job !== context || busy || activeBatch() || pairing) return;
          jobClosed();
          send("recover", context);
        }));
      }
      status(data.notice || (data.interrupted ? "已取消，可在此查看进度。" :
        ({review:"请核对当前任务。", pair:"重新配对后查看进度。", wait:"请稍后查看任务。", upgrade:"需要更新上传器。"})[data.next] || ""));
    } else if (data.kind === "previewExpired") {
      selectionClosed();
      status("预览已过期，请重新选择文件。");
    } else if (data.kind === "admissionPaused") {
      status("正在为更新保留已有作业，请稍后再开始新任务。");
    } else if (data.kind === "note") {
      selectionClosed();
      status(data.text);
    }
    lock();
  }
  window.ui = {
    render,
    site(origin) { text("site", origin); el("address").value = origin; },
    status,
    clearJob() { jobClosed(); },
    clearPreview() { selectionClosed(); },
    progress(message) {
      busy = true;
      cancellable = message.cancellable;
      status(message.message);
      lock();
    },
  };
  document.querySelectorAll("button[data-action]").forEach(button => {
    button.addEventListener("click", () => {
      const action = button.dataset.action;
      if (action === "jobs" && history) {
        history = null;
        jobClosed();
        renderTable();
        send("return_batch");
        return;
      }
      if (["jobs","pair_start","cancel"].includes(action)) selectionClosed();
      if (["jobs","pair_start","clear_job"].includes(action)) jobClosed();
      send(action);
    });
  });
  renderTable();
  send("ready");
});
