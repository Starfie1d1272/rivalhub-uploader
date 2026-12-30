//! Crash-resumable local receipts for the isolated submission gate.
use super::{JobBinding, JobError, JobStore, PreparedJob, is_link, read_private, sync_directory};
use crate::{
    auth::{
        self, ArchiveReceipt, ArchiveUpload, AuthError, AuthorizedTransport, EvidenceReceipt,
        EvidenceStatus, MutationError, RejectionCode, Site, UnconfirmedReason,
    },
    evidence::{CurrentMap, Directory, Selection, valid_guid},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

pub const STATE_SCHEMA: &str = "rivalhub-uploader-job-state/1";
pub(super) const MAX_STATE_BYTES: u64 = 32 * 1024;
const MAX_ATTEMPTS: u8 = 3;
const UNRESOLVED_REVIEW_SECONDS: u64 = 7 * 24 * 60 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateError {
    Job(JobError),
    Auth(AuthError),
    Busy,
    Integrity,
    Storage,
    UseSubmit,
    UseResume,
    NoReceipt,
    Interrupted,
    EarlierEvidence([u8; 64]),
    StaleEvidence([u8; 64]),
}
impl From<JobError> for StateError {
    fn from(e: JobError) -> Self {
        Self::Job(e)
    }
}
impl From<AuthError> for StateError {
    fn from(e: AuthError) -> Self {
        Self::Auth(e)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Submit,
    Resume,
    ArchiveRetry,
    SubmitPreparedArchive,
}

impl Action {
    fn is_explicit_recovery(self) -> bool {
        matches!(self, Self::Resume | Self::ArchiveRetry)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FailureCode {
    InvalidRequest,
    Unauthorized,
    Forbidden,
    NotFound,
    UpdateRequired,
    ContentConflict,
    ValidationFailed,
    RateLimited,
    Rejected,
    Timeout,
    Connection,
    Redirect,
    Server,
    InvalidReceipt,
    CurrentTargetChanged,
    CurrentImportUnknown,
    EvidenceTooLarge,
    ArchiveTooLarge,
    ArchiveStatusUnknown,
    ArchiveReceiptUnknown,
    ArchivePreconditionUnsupported,
    AttemptLimit,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Failure {
    pub code: FailureCode,
    pub http_status: Option<u16>,
    pub retry_not_before_unix: Option<u64>,
}
impl Failure {
    fn local(code: FailureCode) -> Self {
        Self {
            code,
            http_status: None,
            retry_not_before_unix: None,
        }
    }
    fn from_mutation(error: MutationError) -> Self {
        match error {
            MutationError::InvalidRequest => Self::local(FailureCode::InvalidRequest),
            MutationError::Rejected {
                http_status,
                code,
                retry_after_seconds,
            } => {
                let code = match code {
                    RejectionCode::ClientUpdateRequired => FailureCode::UpdateRequired,
                    RejectionCode::ContentConflict => FailureCode::ContentConflict,
                    RejectionCode::ValidationFailed => FailureCode::ValidationFailed,
                    RejectionCode::Unauthorized => FailureCode::Unauthorized,
                    RejectionCode::Forbidden => FailureCode::Forbidden,
                    RejectionCode::NotFound => FailureCode::NotFound,
                    RejectionCode::RateLimited => FailureCode::RateLimited,
                    RejectionCode::Other => FailureCode::Rejected,
                };
                Self {
                    code,
                    http_status: Some(http_status),
                    retry_not_before_unix: retry_after_seconds
                        .or(if code == FailureCode::RateLimited {
                            Some(2)
                        } else {
                            None
                        })
                        .map(|secs| now().saturating_add(u64::from(secs))),
                }
            }
            MutationError::Unconfirmed {
                reason,
                http_status,
            } => {
                let code = match reason {
                    UnconfirmedReason::Timeout => FailureCode::Timeout,
                    UnconfirmedReason::Connection => FailureCode::Connection,
                    UnconfirmedReason::Redirect => FailureCode::Redirect,
                    UnconfirmedReason::Server => FailureCode::Server,
                    UnconfirmedReason::InvalidReceipt => FailureCode::InvalidReceipt,
                };
                Self {
                    code,
                    http_status,
                    retry_not_before_unix: None,
                }
            }
        }
    }
    fn from_archive_mutation(error: MutationError) -> Self {
        let mut failure = Self::from_mutation(error);
        if failure.http_status == Some(413) {
            failure.code = FailureCode::ArchiveTooLarge;
        }
        failure
    }
    fn is_rejection(&self) -> bool {
        matches!(
            self.code,
            FailureCode::InvalidRequest
                | FailureCode::ContentConflict
                | FailureCode::ValidationFailed
                | FailureCode::EvidenceTooLarge
                | FailureCode::ArchiveTooLarge
        )
    }

    fn waits(&self) -> bool {
        self.retry_not_before_unix
            .is_some_and(|deadline| now() < deadline)
    }
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CurrentEvidence {
    Unconfirmed,
    Synced,
    NeedsAttention,
    Changed,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StoredEvidence {
    pub status: EvidenceStatus,
    pub import_id: String,
    pub match_map_id: String,
    pub demo_sha256: String,
    pub issue_codes: Vec<String>,
    pub omitted_issue_count: usize,
}
impl StoredEvidence {
    fn record(receipt: EvidenceReceipt) -> Self {
        let omitted_issue_count = receipt.issue_codes.len().saturating_sub(64);
        Self {
            status: receipt.status,
            import_id: receipt.import_id,
            match_map_id: receipt.match_map_id,
            demo_sha256: receipt.demo_sha256,
            issue_codes: receipt.issue_codes.into_iter().take(64).collect(),
            omitted_issue_count,
        }
    }
    fn valid_for(&self, job: &PreparedJob) -> bool {
        valid_guid(&self.import_id)
            && self.match_map_id == job.manifest.match_map_id
            && self.demo_sha256 == job.manifest.demo_sha256
            && self.issue_codes.len() <= 64
            && self.issue_codes.iter().all(|s| {
                !s.is_empty()
                    && s.len() <= 96
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    tag = "phase",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum EvidenceProgress {
    Prepared,
    AwaitingReceipt {
        attempts: u8,
        last_failure: Option<Failure>,
    },
    Received {
        receipt: StoredEvidence,
        current: CurrentEvidence,
    },
    Observed {
        import_id: String,
        current: CurrentEvidence,
    },
    Review {
        failure: Failure,
    },
    Rejected {
        attempts: u8,
        failure: Failure,
    },
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    tag = "phase",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ArchiveProgress {
    NotStarted,
    AwaitingReceipt {
        attempts: u8,
        last_failure: Option<Failure>,
    },
    Verified {
        receipt: ArchiveReceipt,
    },
    PresentUnknown,
    PresentOnSite,
    Blocked {
        attempts: u8,
        failure: Failure,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobState {
    pub schema: String,
    pub job_id: String,
    pub evidence: EvidenceProgress,
    pub archive: ArchiveProgress,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unresolved_since_unix: Option<u64>,
}
impl JobState {
    fn new(job: &PreparedJob) -> Self {
        Self {
            schema: STATE_SCHEMA.into(),
            job_id: job.id.clone(),
            evidence: match &job.manifest.existing_import {
                Some(import) => EvidenceProgress::Observed {
                    import_id: import.import_id.clone(),
                    current: CurrentEvidence::Unconfirmed,
                },
                None => EvidenceProgress::Prepared,
            },
            archive: ArchiveProgress::NotStarted,
            interrupted: false,
            unresolved_since_unix: None,
        }
    }
    pub(super) fn initialize_archive_only(job: &PreparedJob, dir: &Path) -> Result<(), JobError> {
        let mut state = Self::new(job);
        state.unresolved_since_unix = Some(now());
        let bytes = serde_json::to_vec(&state).map_err(|_| JobError::Integrity)?;
        super::write_new(&dir.join("state.json"), &bytes)
    }

    fn valid_for(&self, job: &PreparedJob) -> bool {
        if self.schema != STATE_SCHEMA || self.job_id != job.id {
            return false;
        }
        if job.manifest.existing_import.is_some()
            != matches!(self.evidence, EvidenceProgress::Observed { .. })
        {
            return false;
        }
        let known = match &self.evidence {
            EvidenceProgress::Received { receipt, .. } if receipt.valid_for(job) => {
                Some(receipt.import_id.as_str())
            }
            EvidenceProgress::Observed { import_id, .. } => {
                if job
                    .manifest
                    .existing_import
                    .as_ref()
                    .is_none_or(|i| i.import_id != *import_id)
                {
                    return false;
                }
                Some(import_id.as_str())
            }
            EvidenceProgress::Received { .. } => return false,
            EvidenceProgress::AwaitingReceipt { attempts, .. }
                if !(1..=MAX_ATTEMPTS).contains(attempts) =>
            {
                return false;
            }
            EvidenceProgress::Rejected { attempts, .. } if *attempts > MAX_ATTEMPTS => {
                return false;
            }
            _ => None,
        };
        match &self.archive {
            ArchiveProgress::NotStarted => true,
            ArchiveProgress::AwaitingReceipt { attempts, .. } => {
                known.is_some() && (1..=MAX_ATTEMPTS).contains(attempts)
            }
            ArchiveProgress::Blocked { attempts, .. } => {
                known.is_some() && *attempts <= MAX_ATTEMPTS
            }
            ArchiveProgress::Verified { receipt } => {
                known == Some(receipt.import_id.as_str())
                    && receipt.archive_sha256 == job.manifest.archive_sha256
                    && receipt.byte_size == job.manifest.archive_bytes
            }
            ArchiveProgress::PresentOnSite => job.manifest.existing_import.is_some(),
            _ => known.is_some(),
        }
    }
    pub fn needs_reconcile(&self) -> bool {
        self.needs_reconcile_at(now())
    }

    fn needs_reconcile_at(&self, at: u64) -> bool {
        let unresolved = match &self.evidence {
            EvidenceProgress::AwaitingReceipt { .. } => true,
            EvidenceProgress::Received { current, .. }
            | EvidenceProgress::Observed { current, .. } => match current {
                CurrentEvidence::Unconfirmed => true,
                CurrentEvidence::Changed => false,
                CurrentEvidence::Synced | CurrentEvidence::NeedsAttention => match &self.archive {
                    ArchiveProgress::Verified { .. } | ArchiveProgress::PresentOnSite => false,
                    ArchiveProgress::Blocked { failure, .. } => !failure.is_rejection(),
                    _ => true,
                },
            },
            _ => false,
        };
        unresolved && self.review_window_elapsed_at(at)
    }

    fn review_window_elapsed_at(&self, at: u64) -> bool {
        // A legacy job without a recorded start or a backward clock jump
        // cannot establish that the recovery window is still open.
        self.unresolved_since_unix
            .is_none_or(|since| since == 0 || at < since || at - since >= UNRESOLVED_REVIEW_SECONDS)
    }

    pub fn execution_exit(&self) -> u8 {
        if self.needs_reconcile() {
            return 3;
        }
        let failure = match (&self.evidence, &self.archive) {
            (EvidenceProgress::Rejected { failure, .. }, _)
            | (_, ArchiveProgress::Blocked { failure, .. }) => Some(failure),
            _ => None,
        };
        if failure.is_some_and(Failure::is_rejection) {
            return 5;
        }
        match self.next_action() {
            "complete" => 0,
            "resume" | "wait" | "pair" | "upgrade" | "archive_retry" => 4,
            _ => 3,
        }
    }

    pub fn next_action(&self) -> &'static str {
        if self.needs_reconcile() {
            return "review";
        }
        match &self.evidence {
            EvidenceProgress::Prepared => "submit",
            EvidenceProgress::AwaitingReceipt { last_failure, .. }
                if last_failure.as_ref().is_some_and(Failure::waits) =>
            {
                "wait"
            }
            EvidenceProgress::AwaitingReceipt {
                last_failure: Some(f),
                ..
            } if matches!(
                f.code,
                FailureCode::CurrentImportUnknown
                    | FailureCode::CurrentTargetChanged
                    | FailureCode::AttemptLimit
            ) =>
            {
                "review"
            }
            EvidenceProgress::AwaitingReceipt {
                last_failure: Some(f),
                ..
            } if matches!(
                f.code,
                FailureCode::UpdateRequired | FailureCode::Unauthorized | FailureCode::Forbidden
            ) =>
            {
                failure_action(f)
            }
            EvidenceProgress::AwaitingReceipt { .. } => "resume",
            EvidenceProgress::Review { .. } => "review",
            EvidenceProgress::Rejected { attempts, .. } if *attempts >= MAX_ATTEMPTS => "review",
            EvidenceProgress::Rejected { failure, .. } => failure_action(failure),
            EvidenceProgress::Observed {
                current: CurrentEvidence::Unconfirmed,
                ..
            } if matches!(self.archive, ArchiveProgress::NotStarted) => "archive_retry",
            EvidenceProgress::Received {
                current: CurrentEvidence::Unconfirmed,
                ..
            }
            | EvidenceProgress::Observed {
                current: CurrentEvidence::Unconfirmed,
                ..
            } => "resume",
            EvidenceProgress::Received {
                current: CurrentEvidence::Changed,
                ..
            }
            | EvidenceProgress::Observed {
                current: CurrentEvidence::Changed,
                ..
            } => "review",
            EvidenceProgress::Received { current, .. }
            | EvidenceProgress::Observed { current, .. } => match &self.archive {
                ArchiveProgress::NotStarted => "resume",
                ArchiveProgress::AwaitingReceipt { last_failure, .. }
                    if last_failure.as_ref().is_some_and(Failure::waits) =>
                {
                    "wait"
                }
                ArchiveProgress::AwaitingReceipt {
                    last_failure: Some(f),
                    ..
                } if f.code == FailureCode::ArchiveReceiptUnknown => "review",
                ArchiveProgress::AwaitingReceipt { .. } => "resume",
                ArchiveProgress::Verified { .. } | ArchiveProgress::PresentOnSite
                    if *current == CurrentEvidence::Synced =>
                {
                    "complete"
                }
                ArchiveProgress::Verified { .. } | ArchiveProgress::PresentOnSite => "review",
                ArchiveProgress::PresentUnknown => "archive_retry",
                ArchiveProgress::Blocked { attempts, .. } if *attempts >= MAX_ATTEMPTS => "review",
                ArchiveProgress::Blocked { failure, .. }
                    if matches!(
                        failure.code,
                        FailureCode::ArchiveStatusUnknown
                            | FailureCode::ArchivePreconditionUnsupported
                            | FailureCode::NotFound
                    ) =>
                {
                    "archive_retry"
                }
                ArchiveProgress::Blocked { failure, .. } => failure_action(failure),
            },
        }
    }
}
fn retry_evidence(failure: &Failure, attempts: u8, action: Action) -> bool {
    attempts < MAX_ATTEMPTS
        && action == Action::Resume
        && matches!(
            failure.code,
            FailureCode::UpdateRequired | FailureCode::Unauthorized | FailureCode::Forbidden
        )
        && !failure.waits()
}

fn retry_archive(failure: &Failure, attempts: u8, action: Action) -> bool {
    attempts < MAX_ATTEMPTS
        && action == Action::ArchiveRetry
        && matches!(
            failure.code,
            FailureCode::ArchiveStatusUnknown
                | FailureCode::ArchivePreconditionUnsupported
                | FailureCode::NotFound
                | FailureCode::Unauthorized
                | FailureCode::Forbidden
        )
        && !failure.waits()
}

fn failure_action(f: &Failure) -> &'static str {
    match f.code {
        FailureCode::Unauthorized | FailureCode::Forbidden => "pair",
        FailureCode::UpdateRequired => "upgrade",
        _ => "review",
    }
}

struct LockedJob {
    job: PreparedJob,
    state: JobState,
    directory: PathBuf,
    _lock: File,
}
impl LockedJob {
    fn finish(mut self) -> (PreparedJob, JobState) {
        self.job.validated_archive = None;
        (self.job, self.state)
    }
    fn save(&self) -> Result<(), StateError> {
        if !self.state.valid_for(&self.job) {
            return Err(StateError::Integrity);
        }
        let bytes = serde_json::to_vec(&self.state).map_err(|_| StateError::Integrity)?;
        if bytes.len() as u64 > MAX_STATE_BYTES {
            return Err(StateError::Integrity);
        }
        let mut temp = tempfile::Builder::new()
            .prefix(".state-")
            .tempfile_in(&self.directory)
            .map_err(|_| StateError::Storage)?;
        temp.write_all(&bytes)
            .and_then(|_| temp.as_file().sync_all())
            .map_err(|_| StateError::Storage)?;
        temp.persist(self.directory.join("state.json"))
            .map_err(|_| StateError::Storage)?;
        sync_directory(&self.directory)?;
        Ok(())
    }
}
pub(super) fn read_state(job: &PreparedJob, directory: &Path) -> Result<JobState, StateError> {
    let path = directory.join("state.json");
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return parse_state(job, None),
        Err(_) => return Err(StateError::Storage),
        Ok(m) if !m.is_file() || is_link(&m) => return Err(StateError::Integrity),
        _ => {}
    }
    let bytes = read_private(&path, MAX_STATE_BYTES)?;
    parse_state(job, Some(&bytes))
}

pub(super) fn parse_state(job: &PreparedJob, bytes: Option<&[u8]>) -> Result<JobState, StateError> {
    let Some(bytes) = bytes else {
        return Ok(JobState::new(job));
    };
    let state: JobState = serde_json::from_slice(bytes).map_err(|_| StateError::Integrity)?;
    if !state.valid_for(job)
        || serde_json::to_vec(&state).map_err(|_| StateError::Integrity)? != bytes
    {
        return Err(StateError::Integrity);
    }
    Ok(state)
}

pub(super) fn lock_file(path: &Path, create: bool) -> Result<File, StateError> {
    match fs::symlink_metadata(path) {
        Ok(m) if !m.is_file() || is_link(&m) => return Err(StateError::Integrity),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(StateError::Storage),
        _ => {}
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .open(path)
        .map_err(|_| StateError::Storage)?;
    lock.try_lock().map_err(|_| StateError::Busy)?;
    Ok(lock)
}

impl JobStore {
    /// Offline status never creates a lock file or publishes a state.
    pub fn status(&self, id: &str) -> Result<(PreparedJob, JobState), StateError> {
        super::cleanup::status(self, id)
    }
    fn lock_for_state(&self, id: &str, binding: &JobBinding) -> Result<LockedJob, StateError> {
        let job = self.read_job(id, Some(binding))?;
        let directory = job
            .archive
            .parent()
            .ok_or(StateError::Integrity)?
            .to_path_buf();
        let lock = lock_file(&directory.join("state.lock"), true)?;
        let job = job.verify_recoverable_archive(true)?;
        let state = read_state(&job, &directory)?;
        Ok(LockedJob {
            job,
            state,
            directory,
            _lock: lock,
        })
    }
    /// Loopback-only, single attempt per explicit invocation. No implicit
    /// retry or production credential is accessed by the offline commands.
    pub fn execute_isolated(
        &self,
        id: &str,
        site: Site,
        action: Action,
    ) -> Result<(PreparedJob, JobState), StateError> {
        self.execute_isolated_cancellable(id, site, action, &AtomicBool::new(false))
    }

    pub fn execute_isolated_cancellable(
        &self,
        id: &str,
        site: Site,
        action: Action,
        cancelled: &AtomicBool,
    ) -> Result<(PreparedJob, JobState), StateError> {
        let client = AuthorizedTransport::isolated(site)?;
        self.execute_bound(id, &client, action, cancelled)
    }

    /// Execute with a pinned isolated session (e.g. a serial batch invocation).
    pub fn execute_bound(
        &self,
        id: &str,
        client: &AuthorizedTransport,
        action: Action,
        cancelled: &AtomicBool,
    ) -> Result<(PreparedJob, JobState), StateError> {
        let site = Site::parse(&client.binding().origin)?;
        self.execute_authorized(id, client, action, cancelled, |binding| {
            check_binding(&site, binding)
        })
    }

    pub(crate) fn execute_authorized(
        &self,
        id: &str,
        client: &AuthorizedTransport,
        action: Action,
        cancelled: &AtomicBool,
        check_binding: impl Fn(&JobBinding) -> Result<(), StateError>,
    ) -> Result<(PreparedJob, JobState), StateError> {
        let binding = JobBinding {
            site_origin: client.binding().origin.clone(),
            pairing_id: client.binding().pairing_id.clone(),
        };
        let mut locked = self.lock_for_state(id, &binding)?;
        let stopped = || cancelled.load(Ordering::Relaxed);
        if stopped() {
            locked.state.interrupted = true;
            locked.save()?;
            return Ok(locked.finish());
        }
        let result = self.execute_locked(
            &mut locked,
            client,
            action,
            &binding,
            stopped,
            check_binding,
        );
        if stopped() && !matches!(result, Err(StateError::Storage | StateError::Integrity)) {
            locked.state.interrupted = true;
            locked.save()?;
            return Ok(locked.finish());
        }
        result?;
        Ok(locked.finish())
    }

    fn execute_locked(
        &self,
        locked: &mut LockedJob,
        client: &AuthorizedTransport,
        action: Action,
        binding: &JobBinding,
        stopped: impl Fn() -> bool,
        check_binding: impl Fn(&JobBinding) -> Result<(), StateError>,
    ) -> Result<(), StateError> {
        if matches!(action, Action::ArchiveRetry | Action::SubmitPreparedArchive)
            && !matches!(
                &locked.state.evidence,
                EvidenceProgress::Received { .. } | EvidenceProgress::Observed { .. }
            )
        {
            return Err(StateError::NoReceipt);
        }
        let stale = locked.state.needs_reconcile();
        if stale && !action.is_explicit_recovery() {
            // A source-driven batch row is not approval to recover an old job.
            // A prior interruption is historical, not this command's exit.
            if locked.state.interrupted {
                locked.state.interrupted = false;
                locked.save()?;
            }
            return Ok(());
        }
        match (&locked.state.evidence, action) {
            (EvidenceProgress::Prepared, Action::Resume) => return Err(StateError::UseSubmit),
            (
                EvidenceProgress::AwaitingReceipt { .. }
                | EvidenceProgress::Received { .. }
                | EvidenceProgress::Rejected { .. },
                Action::Submit,
            ) => return Err(StateError::UseResume),
            _ => {}
        }
        if matches!(
            &locked.state.evidence,
            EvidenceProgress::Review { .. }
                | EvidenceProgress::Observed {
                    current: CurrentEvidence::Changed,
                    ..
                }
        ) || matches!(&locked.state.evidence, EvidenceProgress::Rejected { attempts, failure } if !retry_evidence(failure, *attempts, action))
        {
            return Ok(());
        }
        let origin = &binding.site_origin;
        let map_id = locked.job.manifest.match_map_id.clone();
        let claim_needed = matches!(
            &locked.state.evidence,
            EvidenceProgress::Prepared
                | EvidenceProgress::AwaitingReceipt { .. }
                | EvidenceProgress::Rejected { .. }
                | EvidenceProgress::Received {
                    current: CurrentEvidence::Unconfirmed | CurrentEvidence::Changed,
                    ..
                }
        );
        let never_sent = matches!(&locked.state.evidence, EvidenceProgress::Prepared);
        let prior_uncertain = matches!(
            &locked.state.evidence,
            EvidenceProgress::AwaitingReceipt { .. } | EvidenceProgress::Received { .. }
        );
        // Own the map before reading the directory. Taking ownership after
        // the read could let a resumed job send based on a stale empty map.
        let new_claim = if claim_needed {
            self.claim_evidence(origin, &map_id, &locked.job.id)?
        } else {
            self.check_claim(origin, &map_id, Some(&locked.job.id))?;
            false
        };
        let result = self.advance_locked(locked, client, action, binding, stopped, check_binding);
        if (new_claim || never_sent)
            && !prior_uncertain
            && !matches!(
                locked.state.evidence,
                EvidenceProgress::AwaitingReceipt { .. } | EvidenceProgress::Received { .. }
            )
            && !matches!(result, Err(StateError::Integrity | StateError::Storage))
        {
            self.release_claim(origin, &map_id, &locked.job.id)?;
        }
        result
    }

    fn advance_locked(
        &self,
        locked: &mut LockedJob,
        client: &AuthorizedTransport,
        action: Action,
        binding: &JobBinding,
        stopped: impl Fn() -> bool,
        check_binding: impl Fn(&JobBinding) -> Result<(), StateError>,
    ) -> Result<(), StateError> {
        let origin = &binding.site_origin;
        let map_id = locked.job.manifest.match_map_id.clone();
        if locked.state.interrupted {
            locked.state.interrupted = false;
            locked.save()?;
        }
        let mut observed = observe(&locked.job, &client.targets()?)?;
        if stopped() || (locked.state.needs_reconcile() && !action.is_explicit_recovery()) {
            return Ok(());
        }
        if !matches!(
            &locked.state.evidence,
            EvidenceProgress::Received { .. } | EvidenceProgress::Observed { .. }
        ) {
            if let EvidenceProgress::AwaitingReceipt {
                last_failure: Some(f),
                ..
            } = &locked.state.evidence
                && f.waits()
            {
                return Ok(());
            }
            let attempts = match &locked.state.evidence {
                EvidenceProgress::Prepared => 0,
                EvidenceProgress::AwaitingReceipt { attempts, .. }
                | EvidenceProgress::Rejected { attempts, .. } => *attempts,
                _ => unreachable!(),
            };
            let safe_to_post = can_post(&observed);
            if !safe_to_post || attempts >= MAX_ATTEMPTS {
                let code = if attempts >= MAX_ATTEMPTS {
                    FailureCode::AttemptLimit
                } else if matches!(&observed, Observation::Current(_)) {
                    FailureCode::CurrentImportUnknown
                } else {
                    FailureCode::CurrentTargetChanged
                };
                // Preserve that an earlier request may have committed.
                if matches!(
                    &locked.state.evidence,
                    EvidenceProgress::AwaitingReceipt { .. }
                ) {
                    locked.state.evidence = EvidenceProgress::AwaitingReceipt {
                        attempts,
                        last_failure: Some(Failure::local(code)),
                    };
                } else {
                    locked.state.evidence = EvidenceProgress::Review {
                        failure: Failure::local(code),
                    };
                }
                locked.save()?;
                return Ok(());
            }
            // If a conflict has ever been observed during uncertain recovery,
            // do not infer safety merely because the current receipt disappeared.
            if let EvidenceProgress::AwaitingReceipt {
                last_failure: Some(f),
                ..
            } = &locked.state.evidence
                && matches!(
                    f.code,
                    FailureCode::CurrentImportUnknown
                        | FailureCode::CurrentTargetChanged
                        | FailureCode::AttemptLimit
                )
            {
                return Ok(());
            }
            let request = locked.job.request.as_ref().ok_or(StateError::Integrity)?;
            if request.body.len() > crate::evidence::MAX_EVIDENCE_BYTES {
                locked.state.evidence = EvidenceProgress::Rejected {
                    attempts,
                    failure: Failure::local(FailureCode::EvidenceTooLarge),
                };
                locked.save()?;
                return Ok(());
            }
            check_binding(binding)?;
            if stopped() {
                return Ok(());
            }
            let prior_uncertain = matches!(
                &locked.state.evidence,
                EvidenceProgress::AwaitingReceipt { .. }
            );
            let attempts = attempts + 1;
            let prior_since = locked.state.unresolved_since_unix;
            if attempts == 1 {
                locked.state.unresolved_since_unix = Some(now());
            }
            let prior = std::mem::replace(
                &mut locked.state.evidence,
                EvidenceProgress::AwaitingReceipt {
                    attempts,
                    last_failure: None,
                },
            );
            locked.save()?;
            if stopped() {
                locked.state.evidence = prior;
                locked.state.unresolved_since_unix = prior_since;
                locked.save()?;
                return Ok(());
            }
            match client.post_evidence(request) {
                Ok(receipt) => {
                    let record = StoredEvidence::record(receipt);
                    if !record.valid_for(&locked.job) {
                        return Err(StateError::Integrity);
                    }
                    locked.state.evidence = EvidenceProgress::Received {
                        receipt: record,
                        current: CurrentEvidence::Unconfirmed,
                    };
                    locked.save()?;
                    if stopped() {
                        return Ok(());
                    }
                    observed = observe(&locked.job, &client.targets()?)?;
                }
                Err(error) => {
                    let uncertain = matches!(
                        error,
                        MutationError::Unconfirmed { .. }
                            | MutationError::Rejected {
                                code: RejectionCode::RateLimited,
                                ..
                            }
                    );
                    let failure = Failure::from_mutation(error);
                    locked.state.evidence = if uncertain
                        || (prior_uncertain && retry_evidence(&failure, 0, Action::Resume))
                    {
                        EvidenceProgress::AwaitingReceipt {
                            attempts,
                            last_failure: Some(failure),
                        }
                    } else {
                        EvidenceProgress::Rejected { attempts, failure }
                    };
                    locked.save()?;
                    return Ok(());
                }
            }
        }
        if stopped() {
            return Ok(());
        }
        let archive_only = locked.job.manifest.existing_import.is_some();
        let (import_id, current) = match &mut locked.state.evidence {
            EvidenceProgress::Received { receipt, current } => (receipt.import_id.clone(), current),
            EvidenceProgress::Observed { import_id, current } => (import_id.clone(), current),
            _ => return Err(StateError::Integrity),
        };
        let receipt_current = reconcile(&locked.job, &import_id, &observed);
        if *current != receipt_current {
            *current = receipt_current;
            locked.save()?;
        }
        if !matches!(
            receipt_current,
            CurrentEvidence::Synced | CurrentEvidence::NeedsAttention
        ) {
            return Ok(());
        }
        if !archive_only {
            // Ownership remains durable until the exact ACK is visible in the
            // current directory. The upload has then been reconciled.
            self.release_claim(origin, &map_id, &locked.job.id)?;
        }
        let Observation::Current(map) = observed else {
            unreachable!()
        };
        // The send gate uses age, not the previous status: a fresh response
        // may have restored an exact import previously marked Changed.
        let stale = locked.state.review_window_elapsed_at(now());
        if stale && !action.is_explicit_recovery() {
            return Ok(());
        }
        let action = match action {
            Action::SubmitPreparedArchive => Action::ArchiveRetry,
            _ => action,
        };
        let attempts = match &locked.state.archive {
            ArchiveProgress::NotStarted => 0,
            ArchiveProgress::PresentUnknown if action == Action::ArchiveRetry => 0,
            ArchiveProgress::Blocked { attempts, failure }
                if retry_archive(failure, *attempts, action) =>
            {
                *attempts
            }
            ArchiveProgress::AwaitingReceipt {
                attempts,
                last_failure,
            } => {
                if last_failure
                    .as_ref()
                    .is_some_and(|f| f.waits() || f.code == FailureCode::ArchiveReceiptUnknown)
                {
                    return Ok(());
                }
                *attempts
            }
            _ => return Ok(()),
        };
        // Website presence or an unknown field cannot recover an exact receipt.
        if (archive_only || stale) && map.has_archive != Some(false) {
            if attempts != 0 {
                // Presence alone cannot recover an ACK for these exact bytes.
                locked.state.archive = ArchiveProgress::AwaitingReceipt {
                    attempts,
                    last_failure: Some(Failure::local(FailureCode::ArchiveReceiptUnknown)),
                };
                locked.save()?;
                return Ok(());
            }
            locked.state.archive = if !stale && map.has_archive == Some(true) {
                // Presence is not an acknowledgement of these exact bytes.
                ArchiveProgress::PresentOnSite
            } else {
                ArchiveProgress::Blocked {
                    attempts,
                    failure: Failure::local(FailureCode::ArchiveStatusUnknown),
                }
            };
            locked.save()?;
            return Ok(());
        }
        if attempts == 0 && map.has_archive != Some(false) && action != Action::ArchiveRetry {
            locked.state.archive = if map.has_archive == Some(true) {
                ArchiveProgress::PresentUnknown
            } else {
                ArchiveProgress::Blocked {
                    attempts,
                    failure: Failure::local(FailureCode::ArchiveStatusUnknown),
                }
            };
            locked.save()?;
            return Ok(());
        }
        if attempts >= MAX_ATTEMPTS {
            locked.state.archive = ArchiveProgress::Blocked {
                attempts,
                failure: Failure::local(FailureCode::AttemptLimit),
            };
            locked.save()?;
            return Ok(());
        }
        if !map.archive_precondition_supported
            || !crate::evidence::valid_digest(&locked.job.manifest.evidence_revision)
        {
            let failure = Failure::local(FailureCode::ArchivePreconditionUnsupported);
            locked.state.archive = if stale
                && matches!(
                    locked.state.archive,
                    ArchiveProgress::AwaitingReceipt { .. }
                ) {
                ArchiveProgress::AwaitingReceipt {
                    attempts,
                    last_failure: Some(failure),
                }
            } else {
                ArchiveProgress::Blocked { attempts, failure }
            };
            locked.save()?;
            return Ok(());
        }
        let Some(bytes) = locked.job.validated_archive.as_deref() else {
            locked.state.archive = ArchiveProgress::Blocked {
                attempts,
                failure: Failure::local(FailureCode::ArchiveTooLarge),
            };
            locked.save()?;
            return Ok(());
        };
        check_binding(binding)?;
        if stopped() {
            return Ok(());
        }
        self.check_claim(origin, &map_id, Some(&locked.job.id))?;
        let attempts = attempts + 1;
        let prior = std::mem::replace(
            &mut locked.state.archive,
            ArchiveProgress::AwaitingReceipt {
                attempts,
                last_failure: None,
            },
        );
        locked.save()?;
        if stopped() {
            locked.state.archive = prior;
            locked.save()?;
            return Ok(());
        }
        match client.put_archive(&ArchiveUpload {
            import_id: &import_id,
            match_map_id: &locked.job.manifest.match_map_id,
            evidence_revision: &locked.job.manifest.evidence_revision,
            demo_sha256: &locked.job.manifest.demo_sha256,
            archive_sha256: &locked.job.manifest.archive_sha256,
            schema_version: &locked.job.manifest.source_schema_version,
            exporter_version: &locked.job.manifest.archive_exporter_header,
            bytes,
        }) {
            Ok(receipt) => locked.state.archive = ArchiveProgress::Verified { receipt },
            Err(error) => {
                let uncertain = matches!(
                    error,
                    MutationError::Unconfirmed { .. }
                        | MutationError::Rejected {
                            code: RejectionCode::RateLimited,
                            ..
                        }
                );
                let failure = Failure::from_archive_mutation(error);
                locked.state.archive = if uncertain {
                    ArchiveProgress::AwaitingReceipt {
                        attempts,
                        last_failure: Some(failure),
                    }
                } else {
                    ArchiveProgress::Blocked { attempts, failure }
                };
            }
        }
        locked.save()?;
        Ok(())
    }
}

fn check_binding(site: &Site, binding: &JobBinding) -> Result<(), StateError> {
    let current = auth::binding(site)?;
    if current.origin != binding.site_origin || current.pairing_id != binding.pairing_id {
        return Err(StateError::Job(JobError::InvalidBinding));
    }
    Ok(())
}
struct CurrentReceipt {
    import_id: Option<String>,
    demo_sha256: Option<String>,
    demo_status: String,
    has_archive: Option<bool>,
    archive_precondition_supported: bool,
}
enum Observation {
    Current(CurrentReceipt),
    Missing,
    Changed,
}
fn observe(job: &PreparedJob, value: &Value) -> Result<Observation, StateError> {
    let directory = Directory::deserialize(value).map_err(|_| StateError::Integrity)?;
    Ok(
        match directory.current_map(
            Selection {
                match_map_id: &job.manifest.match_map_id,
                revision: &job.manifest.evidence_revision,
            },
            &job.manifest.demo_sha256,
        ) {
            CurrentMap::Found {
                target,
                import_id,
                demo_sha256,
                demo_status,
                has_archive,
            } if *target == job.target => Observation::Current(CurrentReceipt {
                import_id: import_id.map(str::to_owned),
                demo_sha256: demo_sha256.map(str::to_owned),
                demo_status: demo_status.into(),
                has_archive,
                archive_precondition_supported: value
                    .get("archivePrecondition")
                    .and_then(Value::as_str)
                    == Some("current/1"),
            }),
            CurrentMap::Missing => Observation::Missing,
            _ => Observation::Changed,
        },
    )
}

fn can_post(observed: &Observation) -> bool {
    matches!(observed,Observation::Current(m)
        if m.import_id.is_none() && m.demo_sha256.is_none() && m.demo_status=="finished_pending_demo")
}

fn reconcile(job: &PreparedJob, import_id: &str, observed: &Observation) -> CurrentEvidence {
    match observed {
        Observation::Current(m)
            if m.import_id.as_deref() == Some(import_id)
                && m.demo_sha256.as_deref() == Some(job.manifest.demo_sha256.as_str()) =>
        {
            match m.demo_status.as_str() {
                "synced" => CurrentEvidence::Synced,
                "needs_attention" => CurrentEvidence::NeedsAttention,
                _ => CurrentEvidence::Unconfirmed,
            }
        }
        Observation::Current(m) if m.import_id.is_none() => CurrentEvidence::Unconfirmed,
        Observation::Missing => CurrentEvidence::Unconfirmed,
        _ => CurrentEvidence::Changed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::tests::{binding, catalog_for, test_root};

    #[test]
    fn explicit_recovery_only_for_known_no_commit_failures() {
        for code in [
            FailureCode::UpdateRequired,
            FailureCode::Unauthorized,
            FailureCode::Forbidden,
        ] {
            let failure = Failure::local(code);
            assert!(retry_evidence(&failure, 1, Action::Resume));
            assert!(!retry_evidence(&failure, MAX_ATTEMPTS, Action::Resume));
            assert!(!retry_evidence(&failure, 1, Action::Submit));
            assert!(!retry_evidence(&failure, 1, Action::ArchiveRetry));
        }
        for code in [
            FailureCode::NotFound,
            FailureCode::Unauthorized,
            FailureCode::Forbidden,
            FailureCode::ArchiveStatusUnknown,
        ] {
            let failure = Failure::local(code);
            assert!(retry_archive(&failure, 1, Action::ArchiveRetry));
            assert!(!retry_archive(&failure, MAX_ATTEMPTS, Action::ArchiveRetry));
            assert!(!retry_archive(&failure, 1, Action::Submit));
            assert!(!retry_archive(&failure, 1, Action::Resume));
        }
        let oversized = Failure::from_archive_mutation(MutationError::Rejected {
            http_status: 413,
            code: RejectionCode::ValidationFailed,
            retry_after_seconds: None,
        });
        assert_eq!(oversized.code, FailureCode::ArchiveTooLarge);
        assert!(!retry_archive(&oversized, 1, Action::ArchiveRetry));
        for code in [
            FailureCode::ContentConflict,
            FailureCode::ValidationFailed,
            FailureCode::ArchiveTooLarge,
            FailureCode::Timeout,
            FailureCode::AttemptLimit,
        ] {
            let failure = Failure::local(code);
            assert!(!retry_evidence(&failure, 1, Action::Resume));
            assert!(!retry_archive(&failure, 1, Action::ArchiveRetry));
        }
    }

    #[test]
    #[ignore = "uses the pinned public real-map fixture"]
    fn durable_state_reopens_pending_and_validates_receipt_lineage() {
        let root = test_root();
        let store = JobStore::open(root.path()).unwrap();
        let path = PathBuf::from(std::env::var_os("UPLOADER_PUBLIC_FIXTURE").unwrap());
        let map = store.prepare_zip(&path).unwrap();
        let (catalog, target) = catalog_for(&map);
        let binding = binding();
        let job = store
            .freeze(
                map,
                binding.clone(),
                &catalog,
                crate::evidence::Selection {
                    match_map_id: &target.match_map_id,
                    revision: &target.evidence_revision,
                },
            )
            .unwrap();
        let id = job.id.clone();
        let (_, initial) = store.status(&id).unwrap();
        assert_eq!(initial.next_action(), "submit");
        assert_eq!(
            fs::read_dir(job.archive.parent().unwrap()).unwrap().count(),
            3
        );

        let mut locked = store.lock_for_state(&id, &binding).unwrap();
        assert!(matches!(
            store.lock_for_state(&id, &binding),
            Err(StateError::Busy)
        ));
        assert_eq!(
            super::super::hash(locked.job.validated_archive.as_ref().unwrap()),
            job.manifest.archive_sha256
        );
        locked.state.evidence = EvidenceProgress::AwaitingReceipt {
            attempts: 1,
            last_failure: None,
        };
        // Original schema without a reliable clock is still recoverable by
        // explicit review. A newly recorded attempt has a precise deadline.
        assert!(locked.state.needs_reconcile());
        let since = now();
        locked.state.unresolved_since_unix = Some(since);
        assert!(
            !locked
                .state
                .needs_reconcile_at(since + UNRESOLVED_REVIEW_SECONDS - 1)
        );
        assert!(
            locked
                .state
                .needs_reconcile_at(since + UNRESOLVED_REVIEW_SECONDS)
        );
        assert!(locked.state.needs_reconcile_at(since - 1));
        locked.save().unwrap();
        drop(locked);

        let (read, pending) = store.status(&id).unwrap();
        assert!(read.validated_archive.is_none());
        assert!(matches!(
            pending.evidence,
            EvidenceProgress::AwaitingReceipt { attempts: 1, .. }
        ));
        let mut locked = store.lock_for_state(&id, &binding).unwrap();
        locked.state.evidence = EvidenceProgress::Rejected {
            attempts: 1,
            failure: Failure::local(FailureCode::UpdateRequired),
        };
        locked.save().unwrap();
        drop(locked);
        let mut locked = store.lock_for_state(&id, &binding).unwrap();
        assert_eq!(locked.state.next_action(), "upgrade");
        assert!(
            matches!(&locked.state.evidence, EvidenceProgress::Rejected { attempts: 1, failure } if retry_evidence(failure, 1, Action::Resume))
        );
        locked.state.evidence = EvidenceProgress::AwaitingReceipt {
            attempts: 2,
            last_failure: None,
        };
        locked.save().unwrap();
        let map = serde_json::json!({
            "id":target.match_map_id, "mapName":target.expected_map_name,
            "evidenceRevision":target.evidence_revision,"target":target,"order":target.map_order,
            "completedAt":"2026-06-20T13:00:00Z","scoreA":10,"scoreB":13,
            "importId":null,"demoSha256":null,"demoStatus":"finished_pending_demo","hasArchive":false
        });
        let mut directory = serde_json::json!({"contractVersion":crate::evidence::DIRECTORY_SCHEMA,
            "events":[{"seasonId":target.season_id,"teams":[],"series":[{"id":target.match_id,
                "stageKey":target.stage_key,"entryAId":target.entry_a_id,"entryBId":target.entry_b_id,
                "status":"finished","maps":[map]}]}]});
        assert!(can_post(&observe(&locked.job, &directory).unwrap()));
        let row = &mut directory["events"][0]["series"][0]["maps"][0];
        let import = "12345678-1234-4123-8123-123456789abc";
        row["importId"] = serde_json::json!(import);
        row["demoSha256"] = serde_json::json!(locked.job.manifest.demo_sha256);
        row["demoStatus"] = serde_json::json!("synced");
        // Same hash and current import do not prove an unknown request.
        assert!(!can_post(&observe(&locked.job, &directory).unwrap()));
        assert!(matches!(
            locked.state.evidence,
            EvidenceProgress::AwaitingReceipt { .. }
        ));
        // A validated response binds this exact job to the current import.
        let receipt = StoredEvidence::record(EvidenceReceipt {
            status: EvidenceStatus::Synced,
            import_id: import.into(),
            match_map_id: locked.job.manifest.match_map_id.clone(),
            demo_sha256: locked.job.manifest.demo_sha256.clone(),
            issue_codes: vec![],
        });
        let current = reconcile(
            &locked.job,
            import,
            &observe(&locked.job, &directory).unwrap(),
        );
        assert_eq!(current, CurrentEvidence::Synced);
        locked.state.evidence = EvidenceProgress::Received { receipt, current };
        locked.save().unwrap();
        directory["events"][0]["series"][0]["maps"][0]["evidenceRevision"] =
            serde_json::json!("changed");
        assert_eq!(
            reconcile(
                &locked.job,
                import,
                &observe(&locked.job, &directory).unwrap()
            ),
            CurrentEvidence::Changed
        );
        locked.state.archive = ArchiveProgress::AwaitingReceipt {
            attempts: 1,
            last_failure: None,
        };
        locked.save().unwrap();
        drop(locked);

        let mut locked = store.lock_for_state(&id, &binding).unwrap();
        assert!(matches!(
            locked.state.evidence,
            EvidenceProgress::Received { .. }
        ));
        assert!(matches!(
            locked.state.archive,
            ArchiveProgress::AwaitingReceipt { attempts: 1, .. }
        ));
        locked.state.archive = ArchiveProgress::Blocked {
            attempts: 2,
            failure: Failure {
                code: FailureCode::NotFound,
                http_status: Some(404),
                retry_not_before_unix: None,
            },
        };
        locked.save().unwrap();
        drop(locked);
        let mut locked = store.lock_for_state(&id, &binding).unwrap();
        assert_eq!(locked.state.next_action(), "archive_retry");
        assert!(
            matches!(&locked.state.archive, ArchiveProgress::Blocked { attempts: 2, failure } if retry_archive(failure, 2, Action::ArchiveRetry))
        );
        let mut receipt = ArchiveReceipt {
            status: crate::auth::ArchiveStatus::AlreadyStored,
            import_id: import.into(),
            archive_sha256: "0".repeat(64),
            byte_size: locked.job.manifest.archive_bytes,
            precondition: Some("current/1".into()),
        };
        locked.state.archive = ArchiveProgress::Verified {
            receipt: receipt.clone(),
        };
        assert!(matches!(locked.save(), Err(StateError::Integrity)));
        receipt.archive_sha256 = locked.job.manifest.archive_sha256.clone();
        locked.state.archive = ArchiveProgress::Verified { receipt };
        locked.save().unwrap();
        drop(locked);
        let (again, state) = store.status(&id).unwrap();
        assert_eq!(state.next_action(), "complete");
        assert_eq!(again.request_body(), job.request_body());
        let path = again.archive.parent().unwrap().join("state.json");
        let mut body = fs::read(&path).unwrap();
        body.push(b' ');
        fs::write(path, body).unwrap();
        assert!(matches!(store.status(&id), Err(StateError::Integrity)));
    }
}
