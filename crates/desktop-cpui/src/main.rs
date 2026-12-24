#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod adaptation_question;
mod app;
mod catalog_ui;
mod events;
mod font_feedback_ui;
mod launch_ui;
mod log_ui;
mod metrics_ui;
mod project_ui;
mod recognition_ui;
mod settings_ui;
mod state;
mod terminology_ui;
mod time_ui;
mod token_ui;
mod ui_contract;
#[cfg(test)]
mod ui_tests;
mod views;
mod window_state;
mod workbench_ui;

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};

use clap::Parser;
use cpui::{App, AppControl, Appearance, Attention, Bitmap, Locale, Options, Ui, Window};
use gamel10n_core::{Application, ToolPaths, default_data_directory};
use tokio::sync::RwLock;

use app::{
    Context, REPOSITORY_URL, RUNTIME_SHUTDOWN_TIMEOUT, TASK_STOP_POLL_INTERVAL, TASK_STOP_TIMEOUT,
    UiBridge, UiInput, UiSession, refresh_projects, trigger_action,
};
use state::AppState;
use views::ViewState;
use window_state::WindowState;

#[derive(Parser)]
struct Arguments {
    #[arg(long)]
    data_directory: Option<PathBuf>,
    #[arg(long)]
    tools_directory: Option<PathBuf>,
}

struct DesktopApp {
    ctx: Context,
    state: AppState,
    view: ViewState,
    window_state: WindowState,
    waker_installed: bool,
}

impl DesktopApp {
    fn drain_and_dispatch(&mut self) {
        for _ in 0..16 {
            let drained = self.ctx.bridge.drain(&mut self.state);
            let mut dispatched = false;
            while let Some((action, arg)) = self.state.pending_actions.pop_front() {
                dispatched = true;
                trigger_action(&self.ctx, &mut self.state, &action, &arg);
            }
            if drained == 0 && !dispatched {
                break;
            }
        }
    }
}

impl App for DesktopApp {
    fn update(&mut self, control: &mut AppControl<'_>) {
        if !self.waker_installed {
            self.ctx.bridge.set_waker(control.waker());
            self.waker_installed = true;
        }
        self.drain_and_dispatch();
        if self.state.quit_requested || control.windows().is_empty() {
            control.quit();
        }
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        if !self.waker_installed {
            self.ctx.bridge.set_waker(ui.waker());
            self.waker_installed = true;
        }
        self.window_state.sync_from_ui(ui);
        self.drain_and_dispatch();
        if std::mem::take(&mut self.state.pending_attention) && !ui.window_focused() {
            ui.request_attention(Attention::Informational);
        }
        views::render(ui, &mut self.state, &mut self.view, Some(&self.ctx));
        self.drain_and_dispatch();
        if self.state.quit_requested {
            ui.quit();
        }
    }

    fn close_requested(&mut self, _window: Window) -> bool {
        if self.state.quit_requested {
            return true;
        }
        if self.ctx.switching.swap(true, Ordering::AcqRel) {
            return false;
        }
        let mut input = UiInput::capture(&self.state, String::new());
        settings_ui::cancel_api_test(&self.ctx);
        self.ctx
            .prepare_action(&mut self.state, "close", &mut input);
        self.state.ready = false;
        self.state.activity = "正在保存编辑并暂停后台任务…".into();
        let ctx = self.ctx.clone();
        ctx.runtime.clone().spawn(async move {
            let app = ctx.app().await;
            let flushed = workbench_ui::flush_editor(&ctx, &input).await;
            if !matches!(flushed, Ok(true)) {
                ctx.switching.store(false, Ordering::Release);
                ctx.update(|app| {
                    app.ready = true;
                    app.activity.clear();
                });
                if let Err(error) = flushed {
                    ctx.show_error(&input.project_id, error.to_string());
                }
                return;
            }
            let stopped = tokio::time::timeout(TASK_STOP_TIMEOUT, async {
                loop {
                    if !app.cancel_all_tasks().await
                        && ctx.active_actions.load(Ordering::Acquire) == 0
                    {
                        break;
                    }
                    tokio::time::sleep(TASK_STOP_POLL_INTERVAL).await;
                }
            })
            .await;
            if stopped.is_err() {
                ctx.switching.store(false, Ordering::Release);
                ctx.update(|app| app.ready = true);
                ctx.show_error(
                    &input.project_id,
                    "后台操作仍在退出，程序暂未关闭。请稍后重试。".into(),
                );
                return;
            }
            ctx.bridge.post(|app| app.quit_requested = true);
        });
        false
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        let _ = rfd::MessageDialog::new()
            .set_title("GameL10n 启动失败")
            .set_description(error.to_string())
            .show();
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args = Arguments::parse();
    let runtime = tokio::runtime::Runtime::new()?;
    let data = args.data_directory.unwrap_or_else(default_data_directory);
    let tools = match args.tools_directory {
        Some(root) => ToolPaths::new(root),
        None => ToolPaths::for_application()?,
    };
    let host = runtime.block_on(Application::open(data.clone(), &tools))?;
    let window_state = WindowState::load_default();

    let mut state = AppState {
        software_version: gamel10n_core::metrics::SOFTWARE_VERSION.into(),
        build_git_hash: gamel10n_core::metrics::BUILD_GIT_HASH.into(),
        repository_url: REPOSITORY_URL.into(),
        software_license: env!("CARGO_PKG_LICENSE").into(),
        data_directory: data.display().to_string(),
        can_add_app_bundle: cfg!(target_os = "macos"),
        ready: true,
        font_symptoms: font_feedback_ui::symptom_rows(&[]),
        ..AppState::default()
    };
    workbench_ui::set_kind_labels(&mut state);

    let context = Context {
        host: Arc::new(RwLock::new(host)),
        bridge: Arc::new(UiBridge::default()),
        session: Arc::new(Mutex::new(UiSession::default())),
        catalog: Arc::new(Mutex::new(None)),
        generation: Arc::new(AtomicU64::new(0)),
        edit_generation: Arc::new(AtomicU64::new(0)),
        root_generation: Arc::new(AtomicU64::new(0)),
        log_generation: Arc::new(AtomicU64::new(0)),
        switching: Arc::new(AtomicBool::new(false)),
        active_actions: Arc::new(AtomicUsize::new(0)),
        runtime: runtime.handle().clone(),
        tools,
    };

    let load_initial_view = {
        let ctx = context.clone();
        async move {
            events::connect(ctx.clone()).await;
            if let Err(error) = refresh_projects(&ctx, "").await {
                ctx.show_error("", error.to_string());
            }
            if let Err(error) = settings_ui::refresh(&ctx, None).await {
                ctx.show_error("", error.to_string());
            }
            if let Ok(settings) = ctx.app().await.settings().await
                && let Some(id) = settings.last_game_id
            {
                ctx.update(move |app| app.invoke_action("project", id));
            }
        }
    };
    runtime.spawn(load_initial_view);

    let mut options = Options::new("GameL10n")
        .size(1420, 900)
        .min_size(1120, 720)
        .locale(Locale::zh_cn())
        .appearance(Appearance::System);
    if let Ok(icon) = Bitmap::from_png(include_bytes!("../../desktop/assets/GameL10n.png")) {
        options = options.icon(icon);
    }
    options = window_state.apply_to_options(options);

    let app = DesktopApp {
        ctx: context,
        state,
        view: ViewState::default(),
        window_state: window_state.clone(),
        waker_installed: false,
    };

    if let Err(error) = cpui::run(options, app) {
        runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
        return Err(error.into());
    }
    if let Err(error) = window_state.save() {
        eprintln!("无法保存窗口状态：{error}");
    }
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
    Ok(())
}
