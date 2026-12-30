use crate::service::{Reply, Request, Service, View};
use rivalhub_uploader::{
    auth::Site,
    job::{JobStore, state::Action},
};
use serde::Deserialize;
use std::{
    ffi::OsString,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::sync_channel,
    },
};
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    window::WindowBuilder,
};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Ready,
    Pick,
    PairStart,
    PairOpen,
    PairPoll,
    Cancel,
    Submit { index: usize },
    Jobs,
    Inspect { index: usize },
    Recover,
}

enum UiEvent {
    Command(Command),
    Reply(Reply),
}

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

pub(crate) fn run() -> Result<(), ()> {
    let service = config(std::env::args_os().skip(1))?;
    let origin = service.site.origin().to_owned();
    let event_loop = EventLoopBuilder::<UiEvent>::with_user_event().build();
    let window = WindowBuilder::new()
        .with_visible(false)
        .with_title("RivalHub · Demo 上传")
        .with_inner_size(LogicalSize::new(780, 660))
        .with_min_inner_size(LogicalSize::new(520, 480))
        .build(&event_loop)
        .map_err(|_| ())?;
    let proxy = event_loop.create_proxy();
    let mut web_context = wry::WebContext::new(Some(service.root.join("webview")));
    let webview = wry::WebViewBuilder::new_with_web_context(&mut web_context)
        .with_incognito(true)
        .with_html(include_str!("index.html"))
        .with_initialization_script(include_str!("ui.js"))
        // No subsequent navigation, new windows, custom protocol, or network.
        .with_navigation_handler(|url| url == "about:blank")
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
    let mut recovery = None;
    let mut jobs = Vec::<String>::new();
    let mut has_preview = false;
    let send_json = move |method: &str, value: serde_json::Value| {
        // Only fixed method names, and serialized host data as a single JSON
        // argument. Rendering uses textContent, never innerHTML.
        let script = format!("window.ui.{method}({value})");
        let _ = webview.evaluate_script(&script);
    };
    window.set_visible(true);
    event_loop.run(move |event, _, flow| {
        let _ = (&window, &web_context); // Keep the parent and context alive.
        *flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                cancel.store(true, Ordering::Relaxed);
                sender.take();
                if busy {
                    closing = true;
                    send_json(
                        "progress",
                        serde_json::json!({"message":"正在安全关闭…","cancellable":false}),
                    );
                } else {
                    if let Some(thread) = worker.take() {
                        let _ = thread.join();
                    }
                    *flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(UiEvent::Reply(Reply {
                view,
                authorize_url,
                done,
            })) => {
                if closing && done {
                    if let Some(thread) = worker.take() {
                        let _ = thread.join();
                    }
                    *flow = ControlFlow::Exit;
                    return;
                }
                match &view {
                    View::Pair { .. } => approval = authorize_url,
                    View::Jobs { rows } => jobs = rows.iter().map(|row| row.0.clone()).collect(),
                    View::Job { id, next, .. } => {
                        recovery = action(next).map(|action| (id.clone(), action))
                    }
                    View::Preview { .. } => has_preview = true,
                    View::Note { .. } => has_preview = false,
                };
                if done {
                    busy = false;
                }
                if !done && busy {
                    return;
                }
                if let Ok(data) = serde_json::to_value(view) {
                    send_json("render", data);
                }
            }
            Event::UserEvent(UiEvent::Command(Command::Cancel)) if busy => {
                cancel.store(true, Ordering::Relaxed);
                send_json(
                    "progress",
                    serde_json::json!({"message":"正在取消…","cancellable":false}),
                );
            }
            Event::UserEvent(UiEvent::Command(command)) if !busy && !closing => {
                let (request, phase) = match command {
                    Command::Ready => {
                        send_json("site", serde_json::json!(origin));
                        (Request::PairStatus, "正在查看设备配对…")
                    }
                    Command::PairStart => {
                        approval = None;
                        has_preview = false;
                        (Request::PairStart, "正在发起配对…")
                    }
                    Command::PairOpen => {
                        if let Some(url) = &approval
                            && !open_browser(url)
                        {
                            send_json(
                                "render",
                                serde_json::json!({"kind":"note","text":"无法打开默认浏览器。"}),
                            );
                        }
                        return;
                    }
                    Command::PairPoll => (Request::PairPoll, "正在确认授权…"),
                    Command::Pick => {
                        let Some(path) = rfd::FileDialog::new()
                            .set_parent(&window)
                            .add_filter("CS2 Demo", &["dem", "zip"])
                            .pick_file()
                        else {
                            return;
                        };
                        has_preview = false;
                        recovery = None;
                        (Request::Preview(path), "正在读取文件和匹配比赛…")
                    }
                    Command::Submit { index } if has_preview && index < 64 => {
                        has_preview = false;
                        recovery = None;
                        (Request::Submit(index), "正在复核比赛和上传…")
                    }
                    Command::Jobs => {
                        has_preview = false;
                        recovery = None;
                        (Request::Jobs, "正在读取本地任务…")
                    }
                    Command::Inspect { index } => {
                        let Some(id) = jobs.get(index).cloned() else {
                            return;
                        };
                        (Request::Inspect(id), "正在核对本地任务…")
                    }
                    Command::Recover => {
                        let Some((id, action)) = recovery.take() else {
                            return;
                        };
                        (Request::Execute { id, action }, "正在核对回执与归档…")
                    }
                    _ => return,
                };
                let cancellable = matches!(
                    request,
                    Request::Preview(_) | Request::Submit(_) | Request::Execute { .. }
                );
                cancel.store(false, Ordering::Relaxed);
                if sender.as_ref().is_some_and(|s| s.try_send(request).is_ok()) {
                    busy = true;
                    send_json(
                        "progress",
                        serde_json::json!({"message":phase,"cancellable":cancellable}),
                    );
                } else {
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
        .spawn()
        .is_ok()
}
