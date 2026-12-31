use rivalhub_uploader::{
    auth::{self, AuthError, PairingPermit, PairingState, Site, StartedPairing},
    job::{
        JobError, JobStore, LivePreparation, PreparationReview,
        preview::{Preview, PreviewError},
        state::{
            Action, ArchiveProgress, CurrentEvidence, EvidenceProgress, FailureCode, JobState,
            StateError,
        },
    },
};
use serde::Serialize;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub(crate) enum Request {
    // Native host only. This is not a WebView command or an installer trigger.
    #[allow(dead_code)]
    DrainForUpdate {
        release: Receiver<()>,
        result: Sender<DrainOutcome>,
    },
    PairStatus,
    PairStart {
        generation: u64,
        permit: PairingPermit,
    },
    PairCancel {
        generation: u64,
    },
    Pick(Vec<PathBuf>),
    Submit {
        index: usize,
        row: String,
        generation: u64,
    },
    Skip {
        row: String,
        generation: u64,
    },
    CancelBatch,
    InspectBatch {
        row: String,
        generation: u64,
    },
    RetryBatch {
        row: String,
        generation: u64,
    },
    Jobs,
    Inspect(String),
    Execute {
        id: String,
        action: Action,
    },
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum View {
    Pair {
        status: &'static str,
        can_open: bool,
        connected: bool,
        generation: u64,
        waiting: bool,
        cancelled: bool,
        open_once: bool,
    },
    Batch {
        generation: u64,
        rows: Vec<BatchRow>,
        active: Option<String>,
        busy: bool,
    },
    Preview {
        file: String,
        row_id: String,
        generation: u64,
        map: String,
        score: [u32; 2],
        rows: Vec<Row>,
        selected: Option<usize>,
        truncated: bool,
        conflicting_imports: bool,
    },
    Jobs {
        generation: u64,
        rows: Vec<(String, String)>,
    },
    Job {
        id: String,
        generation: u64,
        phase: &'static str,
        evidence: &'static str,
        archive: &'static str,
        next: &'static str,
        interrupted: bool,
        notice: Option<&'static str>,
    },
    PreviewExpired,
    AdmissionPaused {
        pair_generation: Option<u64>,
    },
    Note {
        text: &'static str,
    },
}

#[derive(Serialize)]
pub(crate) struct Row {
    label: String,
    teams: String,
    detail: String,
    date: String,
    map_id: String,
    pub(crate) enabled: bool,
}

pub(crate) struct Reply {
    pub view: View,
    pub authorize_url: Option<String>,
    pub done: bool,
}

impl Reply {
    fn done(view: View) -> Self {
        Self {
            view,
            authorize_url: None,
            done: true,
        }
    }
    fn note(text: &'static str) -> Self {
        Self::done(View::Note { text })
    }
}

impl Reply {
    fn authorization(
        status: &'static str,
        connected: bool,
        generation: u64,
        flight: Option<&PairFlight>,
        cancelled: bool,
        open_once: bool,
    ) -> Self {
        Self {
            view: View::Pair {
                status,
                connected,
                generation,
                waiting: flight.is_some(),
                can_open: flight.is_some(),
                cancelled,
                open_once,
            },
            authorize_url: flight.map(|flight| flight.started.authorize_url().to_owned()),
            done: true,
        }
    }
}

/// Local worker handoff, not confirmation of any website receipt or approval to install.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DrainOutcome {
    Quiescent { review_required: bool },
    ReviewRequired,
    PersistenceUncertain,
    AlreadyDraining,
    Cancelled,
}

struct Drain {
    release: Receiver<()>,
    result: Option<Sender<DrainOutcome>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HandoffState {
    Review,
    PausedReview,
    PersistenceUncertain,
}

fn storage_uncertain(error: StateError) -> bool {
    matches!(
        error,
        StateError::Storage
            | StateError::Integrity
            | StateError::Job(JobError::Storage | JobError::Integrity)
    )
}

// This uses the actual state projection, not a worker's running/idle flag.
fn record_handoff(
    handoff: &mut HashMap<String, HandoffState>,
    id: &str,
    reply: &Reply,
    executed: bool,
) {
    if !executed && handoff.get(id) == Some(&HandoffState::PersistenceUncertain) {
        return;
    }
    match reply.view {
        View::Job {
            phase: "done",
            next: "complete",
            ..
        } => {
            handoff.remove(id);
        }
        View::Job {
            interrupted: true, ..
        } => {
            handoff.insert(id.to_owned(), HandoffState::PausedReview);
        }
        _ => {
            handoff.insert(id.to_owned(), HandoffState::Review);
        }
    }
}

// The lease remains closed even after a positive reply, until the caller
// releases it (or drops its sender). No cancellation signal reaches a job.
fn poll_drain(drain: &mut Option<Drain>, has_work: bool, handoff: &HashMap<String, HandoffState>) {
    let Some(current) = drain.as_mut() else {
        return;
    };
    if !matches!(current.release.try_recv(), Err(TryRecvError::Empty)) {
        if let Some(result) = current.result.take() {
            let _ = result.send(DrainOutcome::Cancelled);
        }
        *drain = None;
        return;
    }
    if has_work {
        return;
    }
    if let Some(result) = current.result.take() {
        let uncertain = handoff
            .values()
            .any(|s| *s == HandoffState::PersistenceUncertain);
        let needs_review = handoff.values().any(|s| *s == HandoffState::Review);
        let outcome = if uncertain {
            DrainOutcome::PersistenceUncertain
        } else if needs_review {
            DrainOutcome::ReviewRequired
        } else {
            DrainOutcome::Quiescent {
                review_required: !handoff.is_empty(),
            }
        };
        if result.send(outcome).is_err() || uncertain || needs_review {
            *drain = None;
        }
    }
}

struct PairFlight {
    generation: u64,
    started: StartedPairing,
    permit: PairingPermit,
    deadline: Instant,
    next: Instant,
}

fn pairing_deadline(expires_at: &str) -> Instant {
    let unix =
        time::OffsetDateTime::parse(expires_at, &time::format_description::well_known::Rfc3339)
            .map(|expires| expires.unix_timestamp())
            .unwrap_or(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    Instant::now() + Duration::from_secs(unix.saturating_sub(now).clamp(0, 600) as u64)
}

#[derive(Clone, Serialize)]
pub(crate) struct BatchRow {
    pub(crate) id: String,
    name: String,
    phase: &'static str,
    message: String,
    #[serde(rename = "match")]
    matched: Option<String>,
    pub(crate) job_id: Option<String>,
    pub(crate) retryable: bool,
}

struct Entry {
    path: PathBuf,
    view: BatchRow,
}

struct Batch<T = Preview> {
    entries: Vec<Entry>,
    active: Option<usize>,
    generation: u64,
    preview: Option<(u64, T)>,
}

impl<T> Default for Batch<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            active: None,
            generation: 0,
            preview: None,
        }
    }
}

impl<T> Batch<T> {
    fn snapshot(&mut self, busy: bool) -> Reply {
        self.generation += 1;
        Reply {
            view: View::Batch {
                generation: self.generation,
                rows: self.entries.iter().map(|row| row.view.clone()).collect(),
                active: self.active.map(|i| self.entries[i].view.id.clone()),
                busy,
            },
            authorize_url: None,
            done: !busy,
        }
    }

    fn append(&mut self, paths: Vec<PathBuf>) -> bool {
        // Native picker owns paths. Bound the rendered table and all retained
        // path metadata; reject over-limit selections as a whole.
        if self.entries.len().saturating_add(paths.len()) > 512 {
            return false;
        }
        for path in paths {
            if self.entries.iter().any(|r| {
                r.path == path
                    && matches!(
                        r.view.phase,
                        "waiting" | "parsing" | "selecting" | "uploading"
                    )
            }) {
                continue;
            }
            let name = path
                .file_name()
                .map(|name| safe_text(&name.to_string_lossy()))
                .unwrap_or_default();
            self.entries.push(Entry {
                path,
                view: BatchRow {
                    id: format!("row-{}", self.entries.len() + 1),
                    name,
                    phase: "waiting",
                    message: String::new(),
                    matched: None,
                    job_id: None,
                    retryable: false,
                },
            });
        }
        true
    }

    fn finish(&mut self, phase: &'static str, message: impl Into<String>, retryable: bool) {
        if let Some(index) = self.active.take() {
            let row = &mut self.entries[index].view;
            row.phase = phase;
            row.message = message.into();
            row.retryable = retryable && row.job_id.is_none();
        }
        self.preview = None;
    }

    fn has_work(&self) -> bool {
        self.active.is_some() || self.entries.iter().any(|r| r.view.phase == "waiting")
    }

    fn cancel(&mut self) {
        self.finish("cancelled", "已取消", true);
        for row in &mut self.entries {
            if row.view.phase == "waiting" {
                row.view.phase = "cancelled";
                row.view.message = "已取消".into();
                row.view.retryable = true;
            }
        }
    }

    fn matches_preview(&self, row: &str, generation: u64) -> bool {
        self.active.is_some_and(|i| self.entries[i].view.id == row)
            && self.preview.as_ref().is_some_and(|(g, _)| *g == generation)
    }

    fn skip(&mut self, row: &str, generation: u64) -> bool {
        if !self.matches_preview(row, generation) {
            return false;
        }
        self.finish("skipped", "已跳过", false);
        true
    }

    fn retry(&mut self, row: &str, generation: u64) -> bool {
        let Some(i) = self
            .lookup(row, generation)
            .filter(|i| self.entries[*i].view.retryable && self.entries[*i].view.job_id.is_none())
        else {
            return false;
        };
        self.entries[i].view.phase = "waiting";
        self.entries[i].view.message.clear();
        self.entries[i].view.retryable = false;
        true
    }

    fn lookup(&self, row: &str, generation: u64) -> Option<usize> {
        (generation == self.generation)
            .then(|| self.entries.iter().position(|r| r.view.id == row))
            .flatten()
    }

    fn record_job(&mut self, id: &str, reply: &Reply) {
        for entry in &mut self.entries {
            if entry.view.job_id.as_deref() != Some(id) {
                continue;
            }
            let row = &mut entry.view;
            row.retryable = false;
            if let View::Job {
                phase,
                evidence,
                archive,
                notice,
                next,
                ..
            } = &reply.view
            {
                row.phase = if *phase == "done" && *next != "complete" {
                    "needs_attention"
                } else {
                    phase
                };
                row.message = notice.unwrap_or(evidence).to_owned() + " · " + archive;
            } else if let View::Note { text } = &reply.view {
                row.phase = "needs_attention";
                row.message = (*text).to_owned();
            }
        }
    }
}

pub(crate) struct Service {
    pub site: Site,
    pub root: PathBuf,
    pub exporter: Option<PathBuf>,
}

impl Service {
    pub fn run(
        self,
        queue: Receiver<Request>,
        cancel: Arc<AtomicBool>,
        mut publish: impl FnMut(Reply),
    ) {
        let mut batch = Batch::<Preview>::default();
        let mut pairing: Option<PairFlight> = None;
        let mut drain = None;
        let mut handoff = HashMap::new();
        loop {
            if cancel.load(Ordering::Relaxed) && batch.has_work() {
                batch.cancel();
                publish(batch.snapshot(false));
            }
            if batch
                .preview
                .as_ref()
                .is_some_and(|(_, preview)| preview.expired())
            {
                batch.finish("failed", "预览已过期，请重新核对。", true);
                publish(Reply {
                    view: View::PreviewExpired,
                    authorize_url: None,
                    done: false,
                });
                self.advance(&mut batch, &cancel, &mut publish);
            }
            poll_drain(&mut drain, batch.has_work() || pairing.is_some(), &handoff);
            let req = match queue.recv_timeout(Duration::from_secs(1)) {
                Ok(req) => req,
                Err(RecvTimeoutError::Timeout) => {
                    self.poll_pairing(&mut pairing, &mut publish);
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    if let Some(flight) = pairing.take() {
                        flight.permit.cancel();
                        let _ = auth::cancel_pending(&self.site, flight.started.pairing_id());
                    }
                    break;
                }
            };
            // Poll again after waiting: release may arrive while the worker is idle.
            poll_drain(&mut drain, batch.has_work() || pairing.is_some(), &handoff);
            if drain.is_some()
                && matches!(
                    &req,
                    Request::Pick(_)
                        | Request::RetryBatch { .. }
                        | Request::Execute { .. }
                        | Request::PairStart { .. }
                )
            {
                let pair_generation = match req {
                    Request::PairStart { generation, permit } => {
                        permit.cancel();
                        Some(generation)
                    }
                    _ => None,
                };
                publish(Reply::done(View::AdmissionPaused { pair_generation }));
                continue;
            }
            match req {
                Request::DrainForUpdate { release, result } => {
                    if drain.is_some() {
                        let _ = result.send(DrainOutcome::AlreadyDraining);
                    } else {
                        drain = Some(Drain {
                            release,
                            result: Some(result),
                        });
                    }
                }
                Request::Pick(paths) => {
                    if !batch.append(paths) {
                        publish(Reply::note("文件队列最多保留 512 项，请重新启动后继续。"));
                    } else {
                        self.advance(&mut batch, &cancel, &mut publish);
                    }
                }
                Request::Skip { row, generation } => {
                    if batch
                        .preview
                        .as_ref()
                        .is_some_and(|(_, draft)| !draft.expired())
                        && batch.skip(&row, generation)
                    {
                        self.advance(&mut batch, &cancel, &mut publish);
                    } else {
                        publish(batch.snapshot(false));
                    }
                }
                Request::Submit {
                    index,
                    row,
                    generation,
                } => {
                    if !batch.matches_preview(&row, generation)
                        || batch
                            .preview
                            .as_ref()
                            .is_some_and(|(_, draft)| draft.expired())
                    {
                        publish(batch.snapshot(false));
                        continue;
                    }
                    let Some((_, draft)) = batch.preview.take() else {
                        continue;
                    };
                    let Some(choice) = draft
                        .summary()
                        .choices
                        .get(index)
                        .filter(|r| r.available && index < 64)
                    else {
                        batch.preview = Some((generation, draft));
                        publish(batch.snapshot(false));
                        continue;
                    };
                    let map_id = choice.map_id.clone();
                    let active = batch.active.expect("matched active row");
                    batch.entries[active].view.phase = "uploading";
                    batch.entries[active].view.matched = Some(safe_text(&format!(
                        "{} vs {} · {}",
                        choice.team_a, choice.team_b, choice.map
                    )));
                    publish(batch.snapshot(true));
                    self.submit_row(&mut batch, draft, &map_id, &cancel, &mut handoff);
                    self.advance(&mut batch, &cancel, &mut publish);
                }
                Request::CancelBatch => {
                    batch.cancel();
                    publish(batch.snapshot(false));
                }
                Request::RetryBatch { row, generation } => {
                    if batch.retry(&row, generation) {
                        self.advance(&mut batch, &cancel, &mut publish);
                    } else {
                        publish(batch.snapshot(false));
                    }
                }
                Request::InspectBatch { row, generation } => {
                    if let Some(id) = batch
                        .lookup(&row, generation)
                        .and_then(|i| batch.entries[i].view.job_id.clone())
                    {
                        let reply = self.inspect(&id);
                        if handoff.contains_key(&id) {
                            record_handoff(&mut handoff, &id, &reply, false);
                        }
                        batch.record_job(&id, &reply);
                        publish(batch.snapshot(true));
                        publish(reply);
                    } else {
                        publish(batch.snapshot(false));
                    }
                }
                Request::Execute { id, action } => {
                    let reply = match self.store() {
                        Ok(store) => self.execute(&store, &id, action, &cancel, &mut handoff),
                        Err(error) => {
                            if matches!(error.0, PreviewError::State(err) if storage_uncertain(err))
                            {
                                handoff.insert(id.clone(), HandoffState::PersistenceUncertain);
                            }
                            error.reply()
                        }
                    };
                    batch.record_job(&id, &reply);
                    if cancel.load(Ordering::Relaxed) {
                        batch.cancel();
                    }
                    publish(batch.snapshot(true));
                    publish(reply);
                }
                Request::Inspect(id) => {
                    let reply = self.inspect(&id);
                    if handoff.contains_key(&id) {
                        record_handoff(&mut handoff, &id, &reply, false);
                    }
                    publish(reply);
                }
                Request::Jobs => publish(
                    match self.store().and_then(|store| {
                        store
                            .recent_for_site(&self.site)
                            .map_err(StateError::Job)
                            .map_err(Into::into)
                    }) {
                        Ok(rows) => Reply::done(View::Jobs {
                            generation: 0,
                            rows,
                        }),
                        Err(error) => error.reply(),
                    },
                ),
                Request::PairStatus => publish(match auth::binding(&self.site) {
                    Ok(_) => Reply::authorization("设备已配对", true, 0, None, false, false),
                    Err(AuthError::NoCredential | AuthError::NoPairingIdentity) => {
                        let message = if cfg!(feature = "legacy-fixture") {
                            "请为此隔离测试重新配对设备。旧版授权保留不变。"
                        } else {
                            "请先配对设备"
                        };
                        Reply::authorization(message, false, 0, None, false, false)
                    }
                    Err(error) => auth_error(error),
                }),
                Request::PairStart { generation, permit } => {
                    batch.cancel();
                    publish(batch.snapshot(true));
                    if let Some(old) = pairing.take() {
                        old.permit.cancel();
                        let _ = auth::cancel_pending(&self.site, old.started.pairing_id());
                    }
                    match auth::start(self.site.clone()) {
                        Ok(started) => {
                            let deadline = pairing_deadline(started.expires_at());
                            pairing = Some(PairFlight {
                                generation,
                                started,
                                permit,
                                deadline,
                                next: Instant::now(),
                            });
                            if pairing.as_ref().is_some_and(|flight| {
                                flight.permit.is_active() && flight.deadline > Instant::now()
                            }) {
                                publish(Reply::authorization(
                                    "请在浏览器登录 RivalHub 并确认授权，此窗口会自动继续。",
                                    false,
                                    generation,
                                    pairing.as_ref(),
                                    false,
                                    true,
                                ));
                            } else {
                                self.poll_pairing(&mut pairing, &mut publish);
                            }
                        }
                        Err(error) => publish(Reply::authorization(
                            auth_message(error),
                            auth::binding(&self.site).is_ok(),
                            generation,
                            None,
                            !permit.is_active(),
                            false,
                        )),
                    }
                }
                Request::PairCancel { generation } => {
                    if pairing
                        .as_ref()
                        .is_some_and(|flight| flight.generation == generation)
                    {
                        let flight = pairing.take().expect("matching active pairing");
                        flight.permit.cancel();
                        let _ = auth::cancel_pending(&self.site, flight.started.pairing_id());
                    }
                    // Even if polling completed just before this command, report the
                    // actual credential state rather than claiming it was undone.
                    publish(Reply::authorization(
                        "已取消等待。",
                        auth::binding(&self.site).is_ok(),
                        generation,
                        None,
                        true,
                        false,
                    ));
                }
            }
        }
    }

    fn poll_pairing(&self, pairing: &mut Option<PairFlight>, publish: &mut impl FnMut(Reply)) {
        let Some(flight) = pairing.as_mut() else {
            return;
        };
        let now = Instant::now();
        let cancelled = !flight.permit.is_active();
        if cancelled || now >= flight.deadline {
            let Some(flight) = pairing.take() else { return };
            let _ = auth::cancel_pending(&self.site, flight.started.pairing_id());
            publish(Reply::authorization(
                if cancelled {
                    "已取消等待。"
                } else {
                    "授权已过期，请重新配对。"
                },
                auth::binding(&self.site).is_ok(),
                flight.generation,
                None,
                cancelled,
                false,
            ));
            return;
        }
        if now < flight.next {
            return;
        }
        match auth::poll_for(
            self.site.clone(),
            flight.started.pairing_id(),
            &flight.permit,
        ) {
            Ok(PairingState::Pending { expires_at }) => {
                flight.deadline = flight.deadline.min(pairing_deadline(&expires_at));
                flight.next = Instant::now() + Duration::from_secs(1);
            }
            Err(error) if error.retryable() && flight.permit.is_active() => {
                let delay = error.retry_after().unwrap_or(1).clamp(1, 600);
                flight.next = Instant::now() + Duration::from_secs(delay.into());
                publish(Reply::authorization(
                    "正在重试授权连接，请在浏览器确认。",
                    false,
                    flight.generation,
                    Some(flight),
                    false,
                    false,
                ));
            }
            result => {
                let flight = pairing.take().expect("active pairing");
                let cancelled = !flight.permit.is_active()
                    || matches!(result, Err(AuthError::PairingCancelled));
                let (status, connected) = if cancelled {
                    let _ = auth::cancel_pending(&self.site, flight.started.pairing_id());
                    ("已取消等待。", auth::binding(&self.site).is_ok())
                } else {
                    match result {
                        Ok(PairingState::Authorized {
                            active_pairing_id: Some(_),
                        }) => ("设备已配对", true),
                        Ok(PairingState::Authorized { .. }) => {
                            ("站点未提供配对身份，请重新配对。", false)
                        }
                        Ok(PairingState::Expired) => (
                            "授权已过期，请重新配对。",
                            auth::binding(&self.site).is_ok(),
                        ),
                        Err(error) => {
                            let _ = auth::cancel_pending(&self.site, flight.started.pairing_id());
                            (auth_message(error), auth::binding(&self.site).is_ok())
                        }
                        Ok(PairingState::Pending { .. }) => unreachable!("pending handled above"),
                    }
                };
                publish(Reply::authorization(
                    status,
                    connected,
                    flight.generation,
                    None,
                    cancelled,
                    false,
                ));
            }
        }
    }

    /// Only one source is parsed at a time, and a selectable preview is always
    /// paused for an explicit user choice (even if a unique target exists).
    fn advance(&self, batch: &mut Batch, cancel: &AtomicBool, publish: &mut impl FnMut(Reply)) {
        loop {
            if cancel.load(Ordering::Relaxed) {
                batch.cancel();
                publish(batch.snapshot(false));
                return;
            }
            if batch.active.is_some() {
                publish(batch.snapshot(false));
                return;
            }
            let Some(index) = batch.entries.iter().position(|r| r.view.phase == "waiting") else {
                publish(batch.snapshot(false));
                return;
            };
            batch.active = Some(index);
            batch.entries[index].view.phase = "parsing";
            batch.entries[index].view.message = "正在匹配比赛".into();
            publish(batch.snapshot(true));
            let path = batch.entries[index].path.clone();
            match self.store().and_then(|store| {
                store
                    .preview(&path, self.exporter.as_deref(), self.site.clone(), cancel)
                    .map_err(Into::into)
            }) {
                Ok(draft) if !cancel.load(Ordering::Relaxed) => {
                    batch.entries[index].view.phase = "selecting";
                    batch.entries[index].view.message = "请选择比赛地图".into();
                    publish(batch.snapshot(true));
                    let generation = batch.generation;
                    let row = &batch.entries[index].view;
                    let view = preview_view(&draft, generation, row.id.clone(), row.name.clone());
                    batch.preview = Some((generation, draft));
                    publish(Reply::done(view));
                    return;
                }
                Ok(_) => {
                    batch.cancel();
                    publish(batch.snapshot(false));
                    return;
                }
                Err(error) => {
                    let reply = error.reply();
                    let View::Note { text } = reply.view else {
                        unreachable!()
                    };
                    batch.finish(
                        if cancel.load(Ordering::Relaxed) {
                            "cancelled"
                        } else {
                            "failed"
                        },
                        text,
                        true,
                    );
                }
            }
        }
    }

    fn submit_row(
        &self,
        batch: &mut Batch,
        draft: Preview,
        map_id: &str,
        cancel: &AtomicBool,
        handoff: &mut HashMap<String, HandoffState>,
    ) {
        let store = match self.store() {
            Ok(store) => store,
            Err(error) => {
                let View::Note { text } = error.reply().view else {
                    unreachable!()
                };
                batch.finish("failed", text, false);
                return;
            }
        };
        match draft.prepare(&store, self.site.clone(), map_id, cancel) {
            Ok(LivePreparation::Prepared(job)) => {
                let id = job.id().to_owned();
                let action = if job.manifest().existing_import.is_some() {
                    Action::SubmitPreparedArchive
                } else {
                    Action::Submit
                };
                // Persist and bind the exact job ID before any website mutation.
                // A failure hereafter can only be inspected/resumed by that ID.
                let index = batch.active.take().expect("active submission row");
                batch.entries[index].view.job_id = Some(id.clone());
                let result = self.execute(&store, &id, action, cancel, handoff);
                batch.record_job(&id, &result);
            }
            Ok(LivePreparation::Existing { synced, .. }) => batch.finish(
                if synced { "done" } else { "needs_attention" },
                if synced {
                    "统计已同步，数据包已归档。"
                } else {
                    "网站已收到统计，待审核。数据包已归档。"
                },
                false,
            ),
            Ok(LivePreparation::Review(reason)) => batch.finish(
                "needs_attention",
                match reason {
                    PreparationReview::CurrentTargetChanged => "目标地图或版本已变化，请重新核对。",
                    PreparationReview::CurrentImportUnknown => "网站当前状态需要人工核对。",
                    PreparationReview::ArchiveStatusUnknown => {
                        "网站未返回归档状态，请先到网站核对。"
                    }
                    PreparationReview::ArchivePreconditionUnsupported => "网站当前未支持安全归档。",
                },
                false,
            ),
            Err(error) => {
                let View::Note { text } = Error::from(error).reply().view else {
                    unreachable!()
                };
                // No automatic retry after a confirmed candidate; local job
                // publication could have succeeded even if its reply failed.
                batch.finish(
                    if cancel.load(Ordering::Relaxed) {
                        "cancelled"
                    } else {
                        "failed"
                    },
                    text,
                    false,
                );
            }
        }
    }

    fn store(&self) -> Result<JobStore, Error> {
        JobStore::open(&self.root)
            .map_err(StateError::Job)
            .map_err(Into::into)
    }

    fn inspect(&self, id: &str) -> Reply {
        match self
            .store()
            .and_then(|store| store.status_for_site(id, &self.site).map_err(Into::into))
        {
            Ok(state) => job_view(&state),
            Err(error) => error.reply(),
        }
    }

    fn execute(
        &self,
        store: &JobStore,
        id: &str,
        action: Action,
        cancel: &AtomicBool,
        handoff: &mut HashMap<String, HandoffState>,
    ) -> Reply {
        match store.execute_isolated_cancellable(id, self.site.clone(), action, cancel) {
            Ok((_, state)) => {
                let reply = job_view(&state);
                record_handoff(handoff, id, &reply, true);
                reply
            }
            Err(err) => {
                // Keep local write failures sticky until a successful explicit execution
                // of this same job. A readback of older state alone isn't a new receipt.
                if storage_uncertain(err) {
                    handoff.insert(id.to_owned(), HandoffState::PersistenceUncertain);
                }
                // Preserve receipt/status after a failed post-submit read; do not retry here.
                let reply = if let Ok(state) = store.status_for_site(id, &self.site) {
                    failed_job_view(&state, err)
                } else {
                    Error::from(err).reply()
                };
                record_handoff(handoff, id, &reply, false);
                reply
            }
        }
    }
}

fn preview_view(result: &Preview, generation: u64, row_id: String, file: String) -> View {
    const DISPLAY_LIMIT: usize = 64;
    let summary = result.summary();
    View::Preview {
        generation,
        row_id,
        file,
        map: safe_text(&summary.map),
        score: summary.score,
        rows: summary
            .choices
            .iter()
            .take(DISPLAY_LIMIT)
            .map(|row| {
                let event = safe_text(&row.event);
                let date = row
                    .completed_at
                    .as_deref()
                    .map(safe_text)
                    .unwrap_or_default();
                let teams = if row.team_a.is_empty() || row.team_b.is_empty() {
                    safe_text(&row.map_id)
                } else {
                    format!("{} vs {}", safe_text(&row.team_a), safe_text(&row.team_b))
                };
                let score = row
                    .score
                    .map_or(String::new(), |[a, b]| format!(" {a}:{b}"));
                let detail = format!(
                    "图 {} {}{} · {}",
                    row.order,
                    safe_text(&row.map),
                    score,
                    event
                );
                Row {
                    label: format!("{teams} · {detail} {date}"),
                    teams,
                    detail,
                    date,
                    map_id: safe_text(&row.map_id),
                    enabled: row.available,
                }
            })
            .collect(),
        selected: summary
            .choices
            .iter()
            .take(DISPLAY_LIMIT)
            .position(|row| row.available && Some(&row.map_id) == summary.selected.as_ref()),
        truncated: summary.choices.len() > DISPLAY_LIMIT,
        conflicting_imports: summary.conflicting_imports,
    }
}

fn failed_job_view(state: &JobState, error: StateError) -> Reply {
    let mut reply = job_view(state);
    if let View::Job { next, notice, .. } = &mut reply.view {
        *next = match error {
            StateError::Busy => "wait",
            StateError::Job(JobError::InvalidBinding) => "review",
            StateError::Auth(
                AuthError::NoCredential
                | AuthError::NoPairingIdentity
                | AuthError::Http {
                    status: 401 | 403, ..
                },
            ) => "pair",
            StateError::Auth(auth) if auth.retryable() => *next,
            StateError::Auth(AuthError::CredentialUnavailable) => "wait",
            StateError::Auth(_)
            | StateError::Integrity
            | StateError::Storage
            | StateError::EarlierEvidence(_)
            | StateError::StaleEvidence(_) => "review",
            _ => *next,
        };
        *notice = Some(match error {
            StateError::Auth(auth) => auth_message(auth),
            StateError::Job(JobError::InvalidBinding) => "任务所属配对已变化，请核对原配对。",
            StateError::Busy => "任务正在另一个入口执行，请稍后查看。",
            StateError::EarlierEvidence(_) | StateError::StaleEvidence(_) => {
                "已有一项未决任务，请在本地任务中核对。"
            }
            _ => "请核对本地任务状态。",
        });
    }
    reply
}

fn job_view(state: &JobState) -> Reply {
    let evidence = match &state.evidence {
        EvidenceProgress::Prepared => "待提交",
        EvidenceProgress::AwaitingReceipt { .. } => "等待网站回执",
        EvidenceProgress::Received { current, .. } | EvidenceProgress::Observed { current, .. } => {
            match current {
                CurrentEvidence::Synced => "已同步",
                CurrentEvidence::NeedsAttention => "已收到，统计待审核",
                CurrentEvidence::Unconfirmed => "已收到，等待网站确认",
                CurrentEvidence::Changed => "目标已变化，待核对",
            }
        }
        EvidenceProgress::Review { .. } => "待审核",
        EvidenceProgress::Rejected { .. } => "网站拒绝，待核对",
    };
    let archive = match &state.archive {
        ArchiveProgress::NotStarted => "待归档",
        ArchiveProgress::AwaitingReceipt { .. } => "等待归档回执",
        ArchiveProgress::Verified { .. } | ArchiveProgress::PresentOnSite => "已归档",
        ArchiveProgress::PresentUnknown => "归档待核对",
        ArchiveProgress::Blocked { .. } => "归档待处理",
    };
    let evidence_failure = match &state.evidence {
        EvidenceProgress::AwaitingReceipt { last_failure, .. } => last_failure.as_ref(),
        EvidenceProgress::Rejected { failure, .. } | EvidenceProgress::Review { failure } => {
            Some(failure)
        }
        _ => None,
    };
    let archive_failure = match &state.archive {
        ArchiveProgress::AwaitingReceipt { last_failure, .. } => last_failure.as_ref(),
        ArchiveProgress::Blocked { failure, .. } => Some(failure),
        _ => None,
    };
    let notice = archive_failure
        .or(evidence_failure)
        .and_then(|f| match f.code {
            FailureCode::ArchiveTooLarge => Some("数据包超过站点允许的大小，已保留统计回执。"),
            FailureCode::EvidenceTooLarge => Some("统计证据超过上传上限，请核对导出内容。"),
            FailureCode::ContentConflict => Some("网站已存在不同内容，请核对目标和现有记录。"),
            _ => None,
        });
    Reply::done(View::Job {
        id: state.job_id.clone(),
        generation: 0,
        phase: match &state.evidence {
            EvidenceProgress::Received {
                current: CurrentEvidence::Synced,
                ..
            }
            | EvidenceProgress::Observed {
                current: CurrentEvidence::Synced,
                ..
            } if state.next_action() == "complete" => "done",
            EvidenceProgress::AwaitingReceipt { .. }
            | EvidenceProgress::Received {
                current: CurrentEvidence::Unconfirmed,
                ..
            }
            | EvidenceProgress::Observed {
                current: CurrentEvidence::Unconfirmed,
                ..
            } => "unconfirmed",
            _ => "needs_attention",
        },
        evidence,
        archive,
        next: state.next_action(),
        interrupted: state.interrupted,
        notice,
    })
}

struct Error(PreviewError);
impl From<PreviewError> for Error {
    fn from(error: PreviewError) -> Self {
        Self(error)
    }
}
impl From<StateError> for Error {
    fn from(error: StateError) -> Self {
        Self(error.into())
    }
}
impl Error {
    fn reply(self) -> Reply {
        Reply::note(match self.0 {
            PreviewError::Expired => "预览已过期，请重新选择文件。",
            PreviewError::InvalidChoice => "请选择一项可提交的比赛地图。",
            PreviewError::Changed => "文件或配对发生变化，请重新选择文件。",
            PreviewError::RequiredExporter => "读取 DEM 需要官方 CS2DF 6.2.0。",
            PreviewError::UnsupportedFile => "请选择单图 DEM 或 ZIP。",
            PreviewError::State(StateError::Auth(error)) => return auth_error(error),
            PreviewError::State(StateError::EarlierEvidence(_) | StateError::StaleEvidence(_)) => {
                "已有一项未决任务，请在本地任务中核对。"
            }
            PreviewError::State(StateError::Busy) => "任务正在另一个入口执行，请稍后查看。",
            PreviewError::State(
                StateError::Interrupted
                | StateError::Job(JobError::Export(
                    rivalhub_uploader::exporter::ExportError::Cancelled,
                )),
            ) => "已取消。",
            PreviewError::State(StateError::Job(JobError::Export(
                rivalhub_uploader::exporter::ExportError::UntrustedExporter,
            ))) => "请用官方 CS2DF 6.2.0 可执行文件。",
            PreviewError::State(StateError::Job(
                JobError::Input(_) | JobError::UntrustedAnalysis | JobError::Export(_),
            )) => "该地图暂无法读取，请核对文件或重新导出。",
            _ => "本地任务需要核对。可在本地任务中查看状态。",
        })
    }
}
fn auth_error(error: AuthError) -> Reply {
    Reply::note(auth_message(error))
}

fn auth_message(error: AuthError) -> &'static str {
    match error {
        AuthError::NoPairingIntent => "请先开始配对。",
        AuthError::NoCredential
        | AuthError::NoPairingIdentity
        | AuthError::Http { status: 401, .. } => "请先配对设备。",
        AuthError::CredentialUnavailable | AuthError::CredentialBusy => {
            "系统凭据库暂不可用，请稍后重试。"
        }
        AuthError::Timeout | AuthError::Transport => "暂时连不上站点，请检查后重试。",
        AuthError::Http { status: 403, .. } => "此设备暂无赛事访问权限。",
        AuthError::Http { status: 429, .. } => "请求较多，请稍后重试。",
        _ => "站点未能完成请求，请核对连接。",
    }
}
fn safe_text(value: &str) -> String {
    value
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(80)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rivalhub_uploader::job::state::STATE_SCHEMA;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn serial_queue_stale_skip_retry_and_durable_binding() {
        let mut batch = Batch::<()>::default();
        assert!(batch.append(vec![
            PathBuf::from("private/a.zip"),
            PathBuf::from("private/b.dem")
        ]));
        batch.active = Some(0);
        batch.entries[0].view.phase = "selecting";
        let first_snapshot = batch.snapshot(true);
        let first_generation = batch.generation;
        batch.preview = Some((first_generation, ()));
        let first_id = batch.entries[0].view.id.clone();
        assert!(batch.matches_preview(&first_id, first_generation));
        assert!(batch.skip(&first_id, first_generation));
        batch.active = Some(1);
        batch.entries[1].view.phase = "selecting";
        let _ = batch.snapshot(true);
        let second_generation = batch.generation;
        batch.preview = Some((second_generation, ()));
        let second_id = batch.entries[1].view.id.clone();
        assert!(!batch.matches_preview(&first_id, first_generation));
        assert!(!batch.matches_preview(&second_id, first_generation));
        assert!(!batch.matches_preview(&first_id, second_generation));
        assert!(batch.matches_preview(&second_id, second_generation));
        assert!(!batch.skip(&first_id, first_generation));
        assert!(!batch.skip(&second_id, first_generation));
        assert!(batch.lookup(&second_id, first_generation).is_none());

        let serialized = serde_json::to_string(&first_snapshot.view).unwrap();
        assert!(!serialized.contains("private/"));
        assert!(!serialized.contains("private\\\\"));
        assert!(serialized.contains("a.zip"));
        batch.entries[1].view.job_id = Some("a".repeat(64));
        batch.finish("failed", "post interrupted", true);
        assert!(!batch.entries[1].view.retryable);
        assert!(!batch.retry(&second_id, second_generation));
        assert_eq!(batch.entries[0].view.phase, "skipped");
        assert!(batch.append(vec![PathBuf::from("private/c.zip")]));
        batch.cancel();
        assert_eq!(batch.entries[2].view.phase, "cancelled");
        assert!(batch.entries[2].view.retryable);
        assert_eq!(
            batch.entries[1].view.job_id.as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
    }

    #[test]
    fn worker_processes_failures_serially_and_cancels_unstarted_rows() {
        // A nonexistent job root fails before the service reads credentials or
        // opens the network. Exercise the same native advance loop and publish
        // snapshots as a real picker operation, with deterministic cancellation.
        let temp = tempfile::tempdir().unwrap();
        let service = Service {
            site: Site::parse("http://127.0.0.1:9").unwrap(),
            root: temp.path().join("missing"),
            exporter: None,
        };
        let cancel = AtomicBool::new(false);
        let paths = vec![
            temp.path().join("first.zip"),
            temp.path().join("second.dem"),
        ];
        let mut batch = Batch::<Preview>::default();
        assert!(batch.append(paths.clone()));
        let mut active_rows = Vec::new();
        service.advance(&mut batch, &cancel, &mut |reply| {
            if let View::Batch {
                active: Some(id),
                busy: true,
                ..
            } = reply.view
            {
                active_rows.push(id);
            }
        });
        assert_eq!(active_rows, ["row-1", "row-2"]);
        assert!(
            batch
                .entries
                .iter()
                .all(|r| r.view.phase == "failed" && r.view.retryable && r.view.job_id.is_none())
        );
        let mut batch = Batch::<Preview>::default();
        assert!(batch.append(paths));
        let mut active_rows = Vec::new();
        service.advance(&mut batch, &cancel, &mut |reply| {
            if let View::Batch {
                active: Some(id),
                busy: true,
                ..
            } = reply.view
            {
                active_rows.push(id);
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert_eq!(active_rows, ["row-1"]);
        assert!(
            batch
                .entries
                .iter()
                .all(|r| r.view.phase == "cancelled" && r.view.retryable)
        );
        assert!(batch.active.is_none() && batch.preview.is_none());
    }

    #[test]
    fn update_drain_waits_for_accepted_worker_batch_and_releases_admission() {
        use std::sync::mpsc::{channel, sync_channel};
        let temp = tempfile::tempdir().unwrap();
        let service = Service {
            site: Site::parse("http://127.0.0.1:9").unwrap(),
            root: temp.path().join("missing"),
            exporter: None,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let (send, receive) = sync_channel(1);
        let (views, observed) = channel();
        let (unblock, gate) = channel();
        let stop = cancel.clone();
        let worker = std::thread::spawn(move || {
            let mut first = true;
            service.run(receive, stop, |reply| {
                let in_flight = first
                    && matches!(
                        &reply.view,
                        View::Batch {
                            active: Some(_),
                            busy: true,
                            ..
                        }
                    );
                views.send(reply.view).unwrap();
                if in_flight {
                    first = false;
                    gate.recv_timeout(Duration::from_secs(5)).unwrap();
                }
            });
        });

        send.send(Request::Pick(vec![
            temp.path().join("one.zip"),
            temp.path().join("two.zip"),
        ]))
        .unwrap();
        assert!(matches!(
            observed.recv_timeout(Duration::from_secs(5)).unwrap(),
            View::Batch {
                active: Some(_),
                busy: true,
                ..
            }
        ));

        let (lease, release) = channel();
        let (ready, result) = channel();
        send.send(Request::DrainForUpdate {
            release,
            result: ready,
        })
        .unwrap();
        assert!(matches!(result.try_recv(), Err(TryRecvError::Empty)));
        unblock.send(()).unwrap();

        assert_eq!(
            result.recv_timeout(Duration::from_secs(5)).unwrap(),
            DrainOutcome::Quiescent {
                review_required: false
            }
        );
        assert!(!cancel.load(Ordering::Relaxed));
        let remaining: Vec<_> = observed.try_iter().collect();
        assert!(remaining.iter().any(|view| matches!(view,
            View::Batch { rows, busy: false, .. }
                if rows.len() == 2 && rows.iter().all(|r| r.phase == "failed"))));

        // The safety lease stays closed after readiness, so no late pick
        // can slip into the handoff window.
        let third = temp.path().join("three.zip");
        send.send(Request::Pick(vec![third.clone()])).unwrap();
        assert!(matches!(
            observed.recv_timeout(Duration::from_secs(5)).unwrap(),
            View::AdmissionPaused {
                pair_generation: None
            }
        ));
        assert!(!cancel.load(Ordering::Relaxed));

        // Failed candidate/abandoned update releases only the admission gate.
        drop(lease);
        send.send(Request::Pick(vec![third])).unwrap();
        loop {
            if matches!(observed.recv_timeout(Duration::from_secs(5)).unwrap(),
                View::Batch { rows, busy: false, .. } if rows.len() == 3)
            {
                break;
            }
        }
        assert!(!cancel.load(Ordering::Relaxed));
        drop(send);
        worker.join().unwrap();
    }

    #[test]
    fn drain_preserves_unconfirmed_state_and_defers_unsafe_handoff() {
        use std::sync::mpsc::channel;
        let mut state = JobState {
            schema: STATE_SCHEMA.into(),
            job_id: "a".repeat(64),
            evidence: EvidenceProgress::AwaitingReceipt {
                attempts: 1,
                last_failure: None,
            },
            archive: ArchiveProgress::NotStarted,
            interrupted: false,
            unresolved_since_unix: Some(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs(),
            ),
        };
        let mut handoff = HashMap::new();
        let snapshot = serde_json::to_vec(&state).unwrap();
        let reply = job_view(&state);
        assert!(matches!(
            reply.view,
            View::Job {
                phase: "unconfirmed",
                next: "resume",
                ..
            }
        ));
        record_handoff(&mut handoff, &state.job_id, &reply, true);

        let (lease, release) = channel();
        let (ready, result) = channel();
        let mut drain = Some(Drain {
            release,
            result: Some(ready),
        });
        // An active preview or pending pairing is busy even while the UI
        // reports a completed paint. Do not resolve it or cancel on behalf of an updater.
        poll_drain(&mut drain, true, &handoff);
        assert!(matches!(result.try_recv(), Err(TryRecvError::Empty)));
        poll_drain(&mut drain, false, &handoff);
        assert_eq!(result.try_recv().unwrap(), DrainOutcome::ReviewRequired);
        assert!(drain.is_none());
        assert_eq!(serde_json::to_vec(&state).unwrap(), snapshot);
        drop(lease);

        // Only a separately completed explicit pause is stable for local
        // handoff; the real receipt is still unconfirmed and has the same attempt.
        state.interrupted = true;
        let saved = serde_json::to_vec(&state).unwrap();
        record_handoff(&mut handoff, &state.job_id, &job_view(&state), true);
        let (lease, release) = channel();
        let (ready, result) = channel();
        let mut drain = Some(Drain {
            release,
            result: Some(ready),
        });
        poll_drain(&mut drain, false, &handoff);
        assert_eq!(
            result.try_recv().unwrap(),
            DrainOutcome::Quiescent {
                review_required: true
            }
        );
        assert!(drain.is_some());
        assert_eq!(serde_json::to_vec(&state).unwrap(), saved);
        drop(lease);
        poll_drain(&mut drain, false, &handoff);
        assert!(drain.is_none());

        handoff.insert(state.job_id.clone(), HandoffState::PersistenceUncertain);
        record_handoff(&mut handoff, &state.job_id, &job_view(&state), false);
        let (_lease, release) = channel();
        let (ready, result) = channel();
        let mut drain = Some(Drain {
            release,
            result: Some(ready),
        });
        poll_drain(&mut drain, false, &handoff);
        assert_eq!(
            result.try_recv().unwrap(),
            DrainOutcome::PersistenceUncertain
        );
        assert!(drain.is_none());
    }

    #[test]
    fn desktop_recovery_keeps_its_action_when_the_site_is_temporarily_unreachable() {
        let mut state = JobState {
            schema: STATE_SCHEMA.into(),
            job_id: "a".repeat(64),
            evidence: EvidenceProgress::Prepared,
            archive: ArchiveProgress::NotStarted,
            interrupted: false,
            unresolved_since_unix: Some(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs(),
            ),
        };
        for (evidence, expected) in [
            (EvidenceProgress::Prepared, "submit"),
            (
                EvidenceProgress::AwaitingReceipt {
                    attempts: 1,
                    last_failure: None,
                },
                "resume",
            ),
        ] {
            state.evidence = evidence;
            for error in [
                AuthError::Transport,
                AuthError::Timeout,
                AuthError::Http {
                    status: 429,
                    retry_after: Some(30),
                },
            ] {
                let result = failed_job_view(&state, StateError::Auth(error));
                assert!(
                    matches!(result.view, View::Job { next, notice: Some(_), .. } if next == expected)
                );
            }
        }
        let result = failed_job_view(
            &state,
            StateError::Auth(AuthError::Http {
                status: 401,
                retry_after: None,
            }),
        );
        assert!(matches!(result.view, View::Job { next: "pair", .. }));
    }
}
