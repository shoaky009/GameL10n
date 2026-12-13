//! Project log snapshots and search within the displayed log.

use crate::{
    Context,
    view::{App, LogMatch, MainWindow},
};
use gamel10n_core::CoreError;
use regex::{Regex, RegexBuilder};
use slint::{ComponentHandle, SharedString};
use std::{sync::atomic::Ordering, time::Duration};

const LOG_REFRESH_DEBOUNCE: Duration = Duration::from_millis(25);

pub fn install_callbacks(ui: &MainWindow) {
    let mut search = LogSearch::default();
    ui.global::<App>()
        .on_find_log(move |text, query, index| search.find(text, query, index));
}

#[derive(Default)]
pub(crate) struct LogSearch {
    query: SharedString,
    matcher: Option<Regex>,
}

impl LogSearch {
    pub(crate) fn find(&mut self, text: SharedString, query: SharedString, index: i32) -> LogMatch {
        if self.query != query {
            self.matcher = if query.is_empty() {
                None
            } else {
                RegexBuilder::new(&regex::escape(&query))
                    .case_insensitive(true)
                    .build()
                    .ok()
            };
            self.query = query;
        }
        self.matcher
            .as_ref()
            .map_or_else(LogMatch::default, |matcher| {
                find_match(&text, matcher, index)
            })
    }
}

fn find_match(text: &str, matcher: &Regex, requested: i32) -> LogMatch {
    // Core bounds the displayed log to a small tail. Scanning it avoids storing a
    // range per occurrence, even for queries that match almost every character.
    let count = matcher.find_iter(text).count() as i32;
    if count == 0 {
        return LogMatch::default();
    }
    let index = requested.rem_euclid(count);
    let Some(found) = matcher.find_iter(text).nth(index as usize) else {
        return LogMatch::default();
    };
    LogMatch {
        count,
        index,
        start: found.start() as i32,
        end: found.end() as i32,
    }
}

pub struct LogSnapshot {
    epoch: u64,
    revision: u64,
    text: String,
}

pub async fn load_immediate(ctx: &Context, id: &str) -> Result<Option<LogSnapshot>, CoreError> {
    let epoch = ctx.root_generation.load(Ordering::Acquire);
    let revision = {
        let session = ctx
            .session
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if session.requested_project != id {
            return Ok(None);
        }
        ctx.log_generation.fetch_add(1, Ordering::AcqRel) + 1
    };
    let text = ctx.app().await.log_tail(id).await?;
    if ctx.log_generation.load(Ordering::Acquire) != revision
        || ctx.root_generation.load(Ordering::Acquire) != epoch
    {
        return Ok(None);
    }
    Ok(Some(LogSnapshot {
        epoch,
        revision,
        text,
    }))
}

pub fn apply(ctx: &Context, app: &App<'_>, snapshot: Option<LogSnapshot>, project_changed: bool) {
    match snapshot {
        Some(snapshot)
            if ctx.log_generation.load(Ordering::Acquire) == snapshot.revision
                && ctx.root_generation.load(Ordering::Acquire) == snapshot.epoch =>
        {
            app.set_log_text(snapshot.text.into());
        }
        _ if project_changed => {
            app.set_log_text("".into());
        }
        _ => {}
    }
}

pub async fn refresh(ctx: &Context, id: &str) -> Result<(), CoreError> {
    let epoch = ctx.root_generation.load(Ordering::Acquire);
    let revision = {
        let session = ctx
            .session
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if session.requested_project != id {
            return Ok(());
        }
        ctx.log_generation.fetch_add(1, Ordering::AcqRel) + 1
    };
    tokio::time::sleep(LOG_REFRESH_DEBOUNCE).await;
    if ctx.log_generation.load(Ordering::Acquire) != revision
        || ctx.root_generation.load(Ordering::Acquire) != epoch
    {
        return Ok(());
    }
    let text = ctx.app().await.log_tail(id).await?;
    let id = id.to_owned();
    let generation = ctx.log_generation.clone();
    let root_generation = ctx.root_generation.clone();
    ctx.update(move |ui| {
        let app = ui.global::<App>();
        if generation.load(Ordering::Acquire) == revision
            && root_generation.load(Ordering::Acquire) == epoch
            && app.get_project_id().as_str() == id
        {
            app.set_log_text(text.into());
        }
    });
    Ok(())
}
