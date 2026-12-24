//! Project log snapshots and search within the displayed log.

use crate::{app::Context, state::LogMatch};
use gamel10n_core::CoreError;
use regex::{Regex, RegexBuilder};
use std::{sync::atomic::Ordering, time::Duration};

const LOG_REFRESH_DEBOUNCE: Duration = Duration::from_millis(25);

#[derive(Default)]
pub(crate) struct LogSearch {
    query: String,
    matcher: Option<Regex>,
}

impl LogSearch {
    pub(crate) fn find(&mut self, text: &str, query: &str, index: i32) -> LogMatch {
        if self.query != query {
            self.matcher = if query.is_empty() {
                None
            } else {
                RegexBuilder::new(&regex::escape(query))
                    .case_insensitive(true)
                    .build()
                    .ok()
            };
            self.query = query.to_owned();
        }
        self.matcher
            .as_ref()
            .map_or_else(LogMatch::default, |matcher| {
                find_match(text, matcher, index)
            })
    }
}

fn find_match(text: &str, matcher: &Regex, requested: i32) -> LogMatch {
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

pub fn apply(
    ctx: &Context,
    app: &mut crate::state::AppState,
    snapshot: Option<LogSnapshot>,
    project_changed: bool,
) {
    match snapshot {
        Some(snapshot)
            if ctx.log_generation.load(Ordering::Acquire) == snapshot.revision
                && ctx.root_generation.load(Ordering::Acquire) == snapshot.epoch =>
        {
            app.log_text = snapshot.text;
        }
        _ if project_changed => {
            app.log_text.clear();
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
    ctx.update(move |app| {
        if generation.load(Ordering::Acquire) == revision
            && root_generation.load(Ordering::Acquire) == epoch
            && app.project_id == id
        {
            app.log_text = text;
        }
    });
    Ok(())
}
