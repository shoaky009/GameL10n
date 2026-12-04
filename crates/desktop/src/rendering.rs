use i_slint_backend_winit::Backend;
use i_slint_core::graphics::RequestedGraphicsAPI;
use slint::wgpu_30::{WGPUConfiguration, WGPUSettings, wgpu::Backends};
use std::{env, io, os::unix::process::CommandExt, process::Command};

const RETRY_RENDERER: &str = "GAMEL10N_RETRY_RENDERER";

#[derive(Clone, Copy)]
pub enum StartupRenderer {
    Configured,
    Native,
    Software,
}

impl StartupRenderer {
    pub fn select() -> Result<Self, slint::PlatformError> {
        if env::var_os("SLINT_BACKEND").is_some_and(|backend| !backend.is_empty()) {
            return Ok(Self::Configured);
        }
        let (renderer, backend) = match env::var(RETRY_RENDERER).as_deref() {
            Ok("software") => (Self::Software, "software"),
            _ => (Self::Native, "femtovg-wgpu"),
        };
        // BackendSelector treats a WGPU requirement as fatal when no adapter
        // is found. Let winit attempt the renderer and keep its own fallback.
        let mut builder = Backend::builder().with_renderer_name(backend);
        if matches!(renderer, Self::Native) {
            let mut settings = WGPUSettings::default();
            settings.backends = Backends::METAL;
            builder = builder.request_graphics_api(RequestedGraphicsAPI::WGPU30(
                WGPUConfiguration::Automatic(settings),
            ));
        }
        slint::platform::set_platform(Box::new(builder.build()?))
            .map_err(slint::PlatformError::SetPlatformError)?;
        Ok(renderer)
    }

    pub fn retry(self, reason: impl std::fmt::Display) -> Option<io::Result<()>> {
        if !matches!(self, Self::Native) {
            return None;
        }
        eprintln!("GameL10n: {reason}. Retrying with software rendering.");
        Some(relaunch())
    }
}

fn relaunch() -> io::Result<()> {
    // Winit permits one event loop per process, including when initialization fails.
    let mut app = Command::new(env::current_exe()?);
    app.args(env::args_os().skip(1))
        .env(RETRY_RENDERER, "software");
    Err(app.exec())
}
