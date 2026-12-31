use crate::service::{Reply, Request, Service, View};
use base64::{Engine as _, engine::general_purpose::STANDARD};
#[cfg(not(feature = "legacy-fixture"))]
use rivalhub_uploader::auth::Site;
use rivalhub_uploader::{
    auth::PairingPermit,
    job::{JobStore, state::Action},
};
use serde::Deserialize;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{SyncSender, sync_channel},
};
#[cfg(not(feature = "legacy-fixture"))]
use std::{ffi::OsString, path::PathBuf};
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
    window::WindowBuilder,
};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Ready,
    Pick,
    PairStart,
    PairOpen { generation: u64 },
    PairCancel { generation: u64 },
    OpenSite,
    Cancel,
    Submit { index: usize, generation: u64 },
    Skip { generation: u64 },
    InspectBatch { id: String, generation: u64 },
    RetryBatch { id: String, generation: u64 },
    Jobs,
    Inspect { id: String, generation: u64 },
    ReturnBatch,
    ClearJob,
    Recover { id: String, generation: u64 },
}

enum UiEvent {
    Command(Command),
    Reply(Reply),
    BrowserOpened {
        generation: Option<u64>,
        opened: bool,
    },
}

#[cfg(not(feature = "legacy-fixture"))]
fn config(mut args: impl Iterator<Item = OsString>) -> Result<Service, ()> {
    let mut site = None;
    let mut root = None;
    let mut exporter = None;
    while let Some(flag) = args.next() {
        let value = args.next().ok_or(())?;
        let slot = match flag.to_str() {
            Some("--site") if site.is_none() => &mut site,
            Some("--job-root") if root.is_none() => &mut root,
            Some("--exporter") if exporter.is_none() => &mut exporter,
            _ => return Err(()),
        };
        *slot = Some(value);
    }
    let site = Site::parse(site.as_ref().and_then(|s| s.to_str()).ok_or(())?).map_err(|_| ())?;
    // No production origins, even for Pair Start. Candidate has no runtime flag to override.
    if !site.is_loopback() {
        return Err(());
    }
    let root = PathBuf::from(root.ok_or(())?);
    JobStore::open(&root).map_err(|_| ())?;
    Ok(Service {
        site,
        root,
        exporter: exporter.map(PathBuf::from),
    })
}

#[cfg(feature = "legacy-fixture")]
fn fixture_config() -> Result<(Service, std::fs::File), ()> {
    use rivalhub_uploader::legacy_fixture::Launch;
    use std::path::PathBuf;

    if std::env::args_os().nth(1).is_some() {
        return Err(());
    }
    let fixture =
        PathBuf::from(std::env::var_os("RIVALHUB_UPLOADER_LEGACY_FIXTURE_ROOT").ok_or(())?);
    let executable = std::env::current_exe().map_err(|_| ())?;
    let launch = Launch::resolve(&fixture, &executable).ok_or(())?;
    let instance_lock = launch.acquire_instance_lock().ok_or(())?;
    launch.prepare_state().ok_or(())?;
    JobStore::open(&launch.root).map_err(|_| ())?;
    Ok((
        Service {
            site: launch.site,
            root: launch.root,
            // The exporter module verifies the pinned bytes before executing.
            exporter: Some(launch.exporter),
        },
        instance_lock,
    ))
}

pub(crate) fn run() -> Result<(), ()> {
    #[cfg(not(feature = "legacy-fixture"))]
    let service = config(std::env::args_os().skip(1))?;
    #[cfg(feature = "legacy-fixture")]
    let (service, instance_lock) = fixture_config()?;
    let origin = service.site.origin().to_owned();
    let event_loop = EventLoopBuilder::<UiEvent>::with_user_event().build();
    let window = WindowBuilder::new()
        .with_visible(false)
        .with_title(if cfg!(feature = "legacy-fixture") {
            "RivalHub Demo Uploader · 隔离兼容性测试"
        } else {
            "RivalHub Demo Uploader"
        })
        .with_inner_size(LogicalSize::new(1080, 800))
        .with_min_inner_size(LogicalSize::new(820, 640))
        .build(&event_loop)
        .map_err(|_| ())?;
    let proxy = event_loop.create_proxy();
    let mut web_context = wry::WebContext::new(Some(service.root.join("webview")));
    let html = include_str!("index.html");
    // WebView2 describes NavigateToString as a base64 data URI rather than
    // about:blank. Only permit that exact native-owned document, never an
    // arbitrary data URL or any remote/navigation destination.
    let embedded = STANDARD.encode(html);
    let webview = wry::WebViewBuilder::new_with_web_context(&mut web_context)
        .with_incognito(true)
        .with_html(html)
        .with_initialization_script(include_str!("ui.js"))
        // No subsequent navigation, new windows, custom protocol, or network.
        .with_navigation_handler(move |url| {
            url == "about:blank"
                || url.split_once(',').is_some_and(|(header, body)| {
                    header.eq_ignore_ascii_case("data:text/html;charset=utf-8;base64")
                        && body == embedded
                })
        })
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .with_ipc_handler(move |request| {
            if request.body().len() > 256 {
                return;
            }
            if let Ok(command) = serde_json::from_str::<Command>(request.body()) {
                let _ = proxy.send_event(UiEvent::Command(command));
            }
        })
        .build(&window)
        .map_err(|_| ())?;

    let (send, receive) = sync_channel(1);
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    let back = event_loop.create_proxy();
    let worker = std::thread::spawn(move || {
        service.run(receive, stop, |result| {
            let _ = back.send_event(UiEvent::Reply(result));
        })
    });

    let mut sender = Some(send);
    let mut worker = Some(worker);
    let mut busy = false;
    let mut closing = false;
    let mut approval = None::<String>;
    let mut pairing = None::<(u64, PairingPermit)>;
    let mut pair_generation = 0u64;
    let mut recovery = Presented::default();
    let mut opening_browser = false;
    let browser_result = event_loop.create_proxy();
    let mut history = Presented::<Vec<String>>::default();
    let mut preview = Presented::default();
    let send_json = move |method: &str, value: serde_json::Value| {
        // Only fixed method names, and serialized host data as a single JSON
        // argument. Rendering uses textContent, never innerHTML.
        let script = format!("window.ui.{method}({value})");
        let _ = webview.evaluate_script(&script);
    };
    window.set_visible(true);
    event_loop.run(move |event, _, flow| {
        let _ = (&window, &web_context); // Keep the parent and context alive.
        #[cfg(feature = "legacy-fixture")]
        let _ = &instance_lock; // Hold through worker shutdown and the native event loop.
        *flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                preview.clear();
                recovery.clear();
                if let Some((_, permit)) = pairing.take() {
                    permit.cancel();
                }
                shutdown(&cancel, &mut sender, &mut worker, !busy);
                if busy {
                    closing = true;
                    send_json(
                        "progress",
                        serde_json::json!({"message":"正在安全关闭…","cancellable":false}),
                    );
                } else {
                    *flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(UiEvent::Reply(Reply {
                mut view,
                authorize_url,
                done,
            })) => {
                if closing && done {
                    shutdown(&cancel, &mut sender, &mut worker, true);
                    *flow = ControlFlow::Exit;
                    return;
                }
                if matches!(view, View::Preview { .. }) && cancel.load(Ordering::Relaxed) {
                    view = View::Note {
                        text: "已取消。"
                    };
                }
                match &mut view {
                    View::Pair {
                        generation,
                        waiting,
                        cancelled,
                        open_once,
                        ..
                    } => {
                        if *generation == 0 {
                            if pairing.is_some() {
                                return;
                            }
                        } else if pairing.as_ref().is_none_or(|(id, permit)| {
                            id != generation || (!permit.is_active() && !*cancelled)
                        }) {
                            return;
                        }
                        approval = authorize_url;
                        if *open_once && let Some(url) = &approval {
                            opening_browser = true;
                            launch_browser(url.clone(), Some(*generation), &browser_result);
                        }
                        if !*waiting {
                            pairing = None;
                            approval = None;
                            opening_browser = false;
                        }
                    }
                    View::Batch {
                        busy: batch_busy,
                        active,
                        ..
                    } => {
                        busy = *batch_busy;
                        if active.is_none() {
                            preview.clear();
                        } else {
                            recovery.clear();
                            history.clear();
                        }
                    }
                    View::Jobs { generation, rows } => {
                        *generation =
                            history.show(Some(rows.iter().map(|row| row.0.clone()).collect()));
                    }
                    View::Job {
                        id,
                        next,
                        generation,
                        ..
                    } => {
                        *generation =
                            recovery.show(action(next).map(|action| (id.clone(), action)));
                    }
                    View::Preview {
                        generation,
                        row_id,
                        rows,
                        ..
                    } => {
                        *generation = preview.show(Some((
                            row_id.clone(),
                            *generation,
                            rows.iter().map(|row| row.enabled).collect::<Vec<_>>(),
                        )));
                    }
                    View::PreviewExpired => preview.clear(),
                    View::AdmissionPaused { pair_generation } => {
                        if pair_generation.is_some_and(|generation| {
                            pairing.as_ref().is_some_and(|(id, _)| *id == generation)
                        }) {
                            if let Some((_, permit)) = pairing.take() {
                                permit.cancel();
                            }
                            approval = None;
                            opening_browser = false;
                        }
                    }
                    View::Note { .. } => {
                        preview.clear();
                        recovery.clear();
                    }
                };
                if done {
                    busy = false;
                }
                if !done && busy && !matches!(view, View::Batch { .. }) {
                    return;
                }
                if let Ok(data) = serde_json::to_value(view) {
                    send_json("render", data);
                }
            }
            Event::LoopDestroyed => {
                if let Some((_, permit)) = pairing.take() {
                    permit.cancel();
                }
                shutdown(&cancel, &mut sender, &mut worker, true);
            }
            Event::UserEvent(UiEvent::BrowserOpened { generation, opened }) => {
                if generation.is_some_and(|generation| {
                    pairing.as_ref().is_none_or(|(id, _)| *id != generation)
                }) {
                    return;
                }
                opening_browser = false;
                if !opened && !busy && !closing {
                    send_json("status", serde_json::json!("无法打开默认浏览器。"));
                }
            }
            Event::UserEvent(UiEvent::Command(Command::Cancel)) if busy && pairing.is_none() => {
                preview.clear();
                cancel.store(true, Ordering::Relaxed);
                send_json(
                    "progress",
                    serde_json::json!({"message":"正在取消…","cancellable":false}),
                );
            }
            Event::UserEvent(UiEvent::Command(command)) if !busy && !closing => {
                if pairing.is_some()
                    && !matches!(
                        command,
                        Command::PairOpen { .. } | Command::PairCancel { .. }
                    )
                {
                    return;
                }
                let (request, phase) = match command {
                    Command::Ready => {
                        send_json("site", serde_json::json!(origin));
                        (Request::PairStatus, "正在查看设备配对…")
                    }
                    Command::PairStart => {
                        approval = None;
                        preview.clear();
                        recovery.clear();
                        history.clear();
                        opening_browser = false;
                        pair_generation = pair_generation.wrapping_add(1).max(1);
                        let permit = PairingPermit::new();
                        pairing = Some((pair_generation, permit.clone()));
                        (
                            Request::PairStart {
                                generation: pair_generation,
                                permit,
                            },
                            "正在发起配对…",
                        )
                    }
                    Command::PairOpen { generation } => {
                        if pairing
                            .as_ref()
                            .is_some_and(|(id, permit)| *id == generation && permit.is_active())
                            && let Some(url) = approval.clone().filter(|_| !opening_browser)
                        {
                            opening_browser = true;
                            launch_browser(url, Some(generation), &browser_result);
                        }
                        return;
                    }
                    Command::OpenSite => {
                        if !opening_browser {
                            opening_browser = true;
                            // Always the prevalidated literal loopback origin.
                            launch_browser(origin.clone(), None, &browser_result);
                        }
                        return;
                    }
                    Command::PairCancel { generation } => {
                        let Some((id, permit)) = &pairing else { return };
                        if *id != generation || !permit.is_active() {
                            return;
                        }
                        permit.cancel();
                        approval = None;
                        (Request::PairCancel { generation }, "正在取消授权…")
                    }
                    Command::Pick => {
                        let Some(paths) = rfd::FileDialog::new()
                            .set_parent(&window)
                            .add_filter("CS2 Demo", &["dem", "zip"])
                            .pick_files()
                        else {
                            return;
                        };
                        recovery.clear();
                        send_json("clearJob", serde_json::Value::Null);
                        (Request::Pick(paths), "正在读取文件与匹配比赛。")
                    }
                    Command::Submit { index, generation } => {
                        let Some((row, generation, _)) = preview
                            .accept(generation, |(_, _, rows)| rows.get(index) == Some(&true))
                        else {
                            return;
                        };
                        recovery.clear();
                        (
                            Request::Submit {
                                index,
                                row,
                                generation,
                            },
                            "正在复核比赛与上传。",
                        )
                    }
                    Command::Skip { generation } => {
                        let Some((row, generation, _)) = preview.accept(generation, |_| true)
                        else {
                            return;
                        };
                        (Request::Skip { row, generation }, "正在处理下一项。")
                    }
                    Command::InspectBatch { id, generation } => {
                        recovery.clear();
                        (
                            Request::InspectBatch {
                                row: id,
                                generation,
                            },
                            "正在核对本地作业。",
                        )
                    }
                    Command::RetryBatch { id, generation } => {
                        recovery.clear();
                        (
                            Request::RetryBatch {
                                row: id,
                                generation,
                            },
                            "正在重新核对文件。",
                        )
                    }
                    Command::Cancel => {
                        preview.clear();
                        send_json("clearPreview", serde_json::Value::Null);
                        (Request::CancelBatch, "正在取消队列。")
                    }
                    Command::Jobs => {
                        recovery.clear();
                        (Request::Jobs, "正在读取本地任务…")
                    }
                    Command::Inspect { id, generation } => {
                        if history.epoch != generation
                            || history.active.as_ref().is_none_or(|ids| !ids.contains(&id))
                        {
                            return;
                        }
                        recovery.clear();
                        (Request::Inspect(id), "正在核对本地任务…")
                    }
                    Command::ReturnBatch => {
                        history.clear();
                        recovery.clear();
                        send_json("clearJob", serde_json::Value::Null);
                        return;
                    }
                    Command::ClearJob => {
                        recovery.clear();
                        send_json("clearJob", serde_json::Value::Null);
                        return;
                    }
                    Command::Recover { id, generation } => {
                        let Some((_, action)) =
                            recovery.accept(generation, |(current, _)| current == &id)
                        else {
                            return;
                        };
                        (Request::Execute { id, action }, "正在核对回执与归档…")
                    }
                };
                let cancellable = matches!(
                    request,
                    Request::Pick(_)
                        | Request::Submit { .. }
                        | Request::Skip { .. }
                        | Request::RetryBatch { .. }
                        | Request::Execute { .. }
                );
                cancel.store(false, Ordering::Relaxed);
                if sender.as_ref().is_some_and(|s| s.try_send(request).is_ok()) {
                    busy = true;
                    send_json(
                        "progress",
                        serde_json::json!({"message":phase,"cancellable":cancellable}),
                    );
                } else {
                    if let Some((_, permit)) = pairing.take() {
                        permit.cancel();
                    }
                    send_json(
                        "render",
                        serde_json::json!({"kind":"note","text":"任务服务已关闭。"}),
                    );
                }
            }
            _ => {}
        }
    });
}

fn launch_browser(url: String, generation: Option<u64>, report: &EventLoopProxy<UiEvent>) {
    let report = report.clone();
    #[cfg(target_os = "macos")]
    std::thread::spawn(move || {
        let _ = report.send_event(UiEvent::BrowserOpened {
            generation,
            opened: open_browser(&url),
        });
    });
    #[cfg(target_os = "windows")]
    let _ = report.send_event(UiEvent::BrowserOpened {
        generation,
        opened: open_browser(&url),
    });
}

fn shutdown(
    cancel: &AtomicBool,
    sender: &mut Option<SyncSender<Request>>,
    worker: &mut Option<std::thread::JoinHandle<()>>,
    wait: bool,
) {
    cancel.store(true, Ordering::Relaxed);
    sender.take();
    if wait && let Some(worker) = worker.take() {
        let _ = worker.join();
    }
}

/// One pointer to the state that was sent to the view. An older click
/// cannot be reinterpreted against whatever happened to render in the meantime.
struct Presented<T> {
    epoch: u64,
    active: Option<T>,
}

impl<T> Default for Presented<T> {
    fn default() -> Self {
        Self {
            epoch: 0,
            active: None,
        }
    }
}

impl<T> Presented<T> {
    fn clear(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.active = None;
    }

    fn show(&mut self, value: Option<T>) -> u64 {
        self.clear();
        self.active = value;
        self.epoch
    }

    fn accept(&mut self, epoch: u64, matches: impl FnOnce(&T) -> bool) -> Option<T> {
        if epoch != self.epoch || !self.active.as_ref().is_some_and(matches) {
            return None;
        }
        self.active.take()
    }
}

fn action(next: &str) -> Option<Action> {
    match next {
        "submit" => Some(Action::Submit),
        "resume" => Some(Action::Resume),
        "archive_retry" => Some(Action::ArchiveRetry),
        _ => None,
    }
}

#[cfg(target_os = "windows")]
fn open_browser(url: &str) -> bool {
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let url: Vec<u16> = url.encode_utf16().chain(Some(0)).collect();
    // The only URL accepted here comes from Rust's same-origin pairing validator.
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            std::ptr::null(),
            url.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        ) as isize
            > 32
    }
}

#[cfg(target_os = "macos")]
fn open_browser(url: &str) -> bool {
    std::process::Command::new("/usr/bin/open")
        .arg(url)
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_loop_shutdown_cancels_and_joins_even_without_window_close() {
        let (sender, receiver) = sync_channel(1);
        let mut sender = Some(sender);
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let observed = Arc::new(AtomicBool::new(false));
        let result = observed.clone();
        let mut worker = Some(std::thread::spawn(move || {
            let disconnected = matches!(
                receiver.recv_timeout(std::time::Duration::from_secs(1)),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
            );
            result.store(
                disconnected && signal.load(Ordering::Relaxed),
                Ordering::Relaxed,
            );
        }));
        shutdown(&cancel, &mut sender, &mut worker, true);
        shutdown(&cancel, &mut sender, &mut worker, true);
        assert!(sender.is_none() && worker.is_none() && observed.load(Ordering::Relaxed));
    }

    #[test]
    fn recovering_from_a_stale_job_view_cannot_act_on_the_new_job() {
        let mut active = Presented::default();
        let a = active.show(Some(("earlier", Action::Resume)));
        let b = active.show(Some(("new", Action::Submit)));
        assert_eq!(active.accept(a, |(id, _)| *id == "earlier"), None);
        assert_eq!(active.accept(a, |(id, _)| *id == "new"), None);
        assert_eq!(active.accept(b, |(id, _)| *id == "earlier"), None);
        assert_eq!(
            active.accept(b, |(id, _)| *id == "new"),
            Some(("new", Action::Submit))
        );
        assert_eq!(active.accept(b, |(id, _)| *id == "new"), None);
        let c = active.show(Some(("new", Action::ArchiveRetry)));
        active.clear();
        assert_eq!(active.accept(c, |(id, _)| *id == "new"), None);
    }

    #[test]
    fn a_click_from_a_replaced_preview_cannot_submit_the_new_preview() {
        let mut current = Presented::default();
        let a = current.show(Some(vec![true]));
        let b = current.show(Some(vec![true, false]));
        // Row zero is valid in both previews, but the stale click came from A.
        assert_eq!(current.accept(a, |rows| rows.first() == Some(&true)), None);
        assert_eq!(current.accept(b, |rows| rows.get(1) == Some(&true)), None);
        assert_eq!(
            current.accept(b, |rows| rows.first() == Some(&true)),
            Some(vec![true, false])
        );
        assert_eq!(current.accept(b, |rows| rows.first() == Some(&true)), None);
    }
}
