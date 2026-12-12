//! Project-local UI messages. Provider diagnostics are written separately by their owner.
use crate::{AppEvent, Application, CoreError};
use gamel10n_translation::files::io_error;
use std::{
    fs::{self, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use tokio::sync::mpsc;

pub const LOGS_DIR: &str = "logs";

const FILE_PROGRESS_CHANNEL_CAPACITY: usize = 32;
const LOG_TAIL_MAX_BYTES: u64 = 50_000;

fn read_log_tail(directory: &Path) -> Result<String, CoreError> {
    if !directory.is_dir() {
        return Ok(String::new());
    }
    let latest = fs::read_dir(directory)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "log")
                && path
                    .file_stem()
                    .is_some_and(|name| name.as_encoded_bytes().iter().all(u8::is_ascii_digit))
        })
        .max();
    let Some(path) = latest else {
        return Ok(String::new());
    };

    let mut file = fs::File::open(path)?;
    let length = file.metadata()?.len();
    let start = length.saturating_sub(LOG_TAIL_MAX_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity((length - start) as usize);
    file.read_to_end(&mut bytes)?;
    Ok(log_messages(&String::from_utf8_lossy(&bytes)))
}

fn log_messages(text: &str) -> String {
    // The tail may start mid-message. Legacy files also interleave JSON diagnostics.
    let mut in_message = false;
    let mut output = String::with_capacity(text.len());
    for line in text.lines() {
        if line.starts_with('[') && line.as_bytes().get(3) == Some(&b':') {
            in_message = true;
        } else if in_message && serde_json::from_str::<serde_json::Value>(line).is_ok() {
            in_message = false;
        }
        if in_message {
            if !output.is_empty() {
                output.push('\n');
            }
            output.push_str(line);
        }
    }
    output
}

#[derive(Clone, Copy)]
pub(crate) enum LogSource {
    Application,
    Model,
}

impl LogSource {
    pub(crate) fn from_model(from_model: bool) -> Self {
        if from_model {
            Self::Model
        } else {
            Self::Application
        }
    }

    pub(crate) fn for_error(error: &CoreError) -> Self {
        Self::from_model(matches!(error, CoreError::WithModelOutput(_)))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct FileProgress {
    sender: mpsc::Sender<String>,
}

impl FileProgress {
    pub(crate) fn file(&self, action: &str, path: &Path, name: &str) {
        let size = fs::metadata(path)
            .ok()
            .filter(|metadata| metadata.is_file())
            .map(|metadata| {
                let bytes = metadata.len();
                let units = ["B", "KB", "MB", "GB", "TB"];
                let mut value = bytes as f64;
                let mut unit = 0;
                while value >= 1024.0 && unit < units.len() - 1 {
                    value /= 1024.0;
                    unit += 1;
                }
                if unit == 0 {
                    format!("（{bytes} B）")
                } else {
                    format!("（{value:.2} {}）", units[unit])
                }
            })
            .unwrap_or_default();
        let _ = self.sender.blocking_send(format!("{action}：{name}{size}"));
    }
}

impl Application {
    pub(crate) async fn run_file_task<T: Send + 'static>(
        &self,
        id: &str,
        operation: &str,
        task: impl FnOnce(FileProgress) -> Result<T, CoreError> + Send + 'static,
    ) -> Result<T, CoreError> {
        // Bound pending messages so processing many small files cannot accumulate UI work.
        let (sender, mut receiver) = mpsc::channel(FILE_PROGRESS_CHANNEL_CAPACITY);
        let mut worker = tokio::task::spawn_blocking(move || task(FileProgress { sender }));
        let result = loop {
            tokio::select! {
                result = &mut worker => break result,
                Some(message) = receiver.recv() => self.progress(id, operation, &message).await,
            }
        };
        while let Ok(message) = receiver.try_recv() {
            self.progress(id, operation, &message).await;
        }
        result?
    }

    pub async fn log(&self, id: &str, message: &str) -> Result<(), CoreError> {
        self.log_from(id, message, LogSource::Application).await
    }

    pub async fn log_error(&self, id: &str, error: &CoreError) -> Result<(), CoreError> {
        self.log_from(id, &error.to_string(), LogSource::for_error(error))
            .await
    }

    pub(crate) async fn lock_log(&self, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let mutex = {
            let mut gates = self.log_gates.lock().await;
            gates.retain(|_, lock| lock.strong_count() > 0);
            if let Some(lock) = gates.get(id).and_then(std::sync::Weak::upgrade) {
                lock
            } else {
                let lock = std::sync::Arc::new(tokio::sync::Mutex::new(()));
                gates.insert(id.to_owned(), std::sync::Arc::downgrade(&lock));
                lock
            }
        };
        mutex.lock_owned().await
    }

    fn log_directory(&self, id: &str) -> Result<PathBuf, CoreError> {
        if id.is_empty() {
            Ok(self.data_directory().join(LOGS_DIR))
        } else {
            Ok(self.project_directory(id)?.join(LOGS_DIR))
        }
    }

    pub(crate) async fn log_from(
        &self,
        id: &str,
        message: &str,
        source: LogSource,
    ) -> Result<(), CoreError> {
        let message = match source {
            LogSource::Application => message.trim_end_matches(['.', '。']),
            LogSource::Model => message,
        };
        let directory = self.log_directory(id)?;
        let now = chrono::Local::now();
        let line = format!("[{}] {}", now.format("%H:%M:%S"), message);
        let path = directory.join(format!("{}.log", now.format("%Y%m%d")));
        let _guard = self.lock_log(id).await;
        let line = tokio::task::spawn_blocking(move || -> Result<String, CoreError> {
            fs::create_dir_all(&directory).map_err(|error| io_error(&directory, error))?;
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(|error| io_error(&path, error))?;
            writeln!(file, "{line}").map_err(|error| io_error(&path, error))?;
            Ok(line)
        })
        .await??;
        let _ = self.events.send(AppEvent::Log {
            project_id: id.into(),
            line,
        });
        Ok(())
    }

    pub async fn log_tail(&self, id: &str) -> Result<String, CoreError> {
        let directory = self.log_directory(id)?;
        let _guard = self.lock_log(id).await;
        tokio::task::spawn_blocking(move || read_log_tail(&directory)).await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn log_tail_reads_only_complete_messages_from_the_latest_dated_log() {
        let root = tempfile::tempdir().unwrap();
        let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("tools"))
            .await
            .unwrap();
        assert_eq!(app.log_tail("").await.unwrap(), "");

        let logs = app.data_directory().join(LOGS_DIR);
        fs::create_dir_all(&logs).unwrap();
        for name in ["20250101.log", "20260101.log.json", "provider.log"] {
            fs::write(logs.join(name), "[10:00:00] ignored").unwrap();
        }
        let messages = concat!(
            "\r\n[10:00:01] 正在分析。\r\n\r\n第二行\r\n",
            "{\"diagnostic\":true}\r\nhidden\r\n",
            "[10:00:02] 结果\r\n{not JSON}\r\n",
        );
        // Start the tail inside the first multibyte character of a long, incomplete entry.
        let padding = "x".repeat(LOG_TAIL_MAX_BYTES as usize - messages.len() - 2);
        fs::write(
            logs.join("20250102.log"),
            format!("[10:00:00] 中{padding}{messages}"),
        )
        .unwrap();
        assert_eq!(
            app.log_tail("").await.unwrap(),
            "[10:00:01] 正在分析。\n\n第二行\n[10:00:02] 结果\n{not JSON}"
        );
    }

    #[tokio::test]
    async fn model_log_preserves_punctuation_and_stays_in_its_project() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        fs::create_dir(&game).unwrap();
        let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("tools"))
            .await
            .unwrap();
        let id = app.add_project(&game).await.unwrap().id;
        let mut events = app.subscribe();
        let message = "已确认。\nSee version 1.2.";
        app.log_from(&id, message, LogSource::Model).await.unwrap();
        let AppEvent::Log { project_id, line } = events.try_recv().unwrap() else {
            panic!("expected a log event");
        };
        assert_eq!(project_id, id);
        assert_eq!(line.split_once("] ").unwrap().1, message);
        assert!(app.log_tail(&id).await.unwrap().ends_with(&line));
        assert!(!app.log_tail("").await.unwrap().contains(message));
    }

    #[tokio::test]
    async fn application_log_omits_terminal_periods_in_the_file_and_event() {
        let root = tempfile::tempdir().unwrap();
        let app = Application::open(root.path().join("data"), &crate::ToolPaths::new("tools"))
            .await
            .unwrap();
        let mut events = app.subscribe();
        for (message, expected) in [
            ("已加载资源。", "已加载资源"),
            ("Loaded version 1.2.", "Loaded version 1.2"),
            ("已加载资源。\n等待确认。", "已加载资源。\n等待确认"),
        ] {
            app.log("", message).await.unwrap();
            let AppEvent::Log { line, .. } = events.try_recv().unwrap() else {
                panic!("expected a log event");
            };
            assert_eq!(line.split_once("] ").unwrap().1, expected);
            assert!(app.log_tail("").await.unwrap().ends_with(&line));
        }
    }
}
