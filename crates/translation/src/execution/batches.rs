use super::*;

fn validation_feedback(
    units: &[PendingTranslation],
    issues: &[RecordedIssue],
) -> BTreeMap<String, Vec<String>> {
    let mut feedback = BTreeMap::new();
    if issues.is_empty() {
        return feedback;
    }
    for unit in units {
        let messages: Vec<_> = issues
            .iter()
            .filter(|issue| {
                issue.unit_id.as_deref() == Some(&unit.id)
                    && !matches!(
                        issue.code.as_str(),
                        ISSUE_PROVIDER_REFUSAL
                            | ISSUE_PROVIDER_REQUEST_FAILED
                            | ISSUE_REQUEST_OUTCOME_UNKNOWN
                    )
                    && issue
                        .memory_key
                        .as_ref()
                        .is_none_or(|key| key == &unit.memory_key)
            })
            .map(|issue| issue.message.clone())
            .collect();
        if !messages.is_empty() {
            feedback.insert(unit.id.clone(), messages);
        }
    }
    feedback
}

enum BatchOutcome {
    NotSent,
    Response(TranslationResponse),
    Failed(ProviderError),
}

impl From<Result<TranslationResponse, ProviderError>> for BatchOutcome {
    fn from(result: Result<TranslationResponse, ProviderError>) -> Self {
        match result {
            Ok(response) => Self::Response(response),
            Err(error) if error.is_cancelled() && !error.outcome_unknown => Self::NotSent,
            Err(error) => Self::Failed(error),
        }
    }
}

type BatchCompletion = (u64, BatchOutcome);
type JoinedBatch = Result<BatchCompletion, tokio::task::JoinError>;

async fn next_batch(
    queued: &mut Option<JoinedBatch>,
    tasks: &mut tokio::task::JoinSet<BatchCompletion>,
) -> Option<JoinedBatch> {
    match queued.take() {
        Some(joined) => Some(joined),
        None => tasks.join_next().await,
    }
}

pub(super) fn provider_refusal_scopes(
    providers: &[OpenAiProvider],
    options: &TranslationOptions,
) -> Vec<String> {
    providers
        .iter()
        .map(|provider| request_key(provider.identity(), &[], options))
        .collect()
}

struct InFlightBatch<'a> {
    groups: Batch<'a>,
    feedback: BTreeMap<String, Vec<String>>,
    provider_index: usize,
    checking_size: bool,
    remaining_providers: Vec<usize>,
    intent: TranslationIntent,
    retries: usize,
    previously_pending: bool,
    failure: ExecutionError,
    recovery_kind: BatchFailureKind,
    outcome_unknown: bool,
}

impl InFlightBatch<'_> {
    fn can_clear_on_stop(&self, outcome: &BatchOutcome) -> bool {
        // A cancelled retry or a 429 says nothing about an earlier attempt.
        !self.previously_pending
            && !self.outcome_unknown
            && match outcome {
                BatchOutcome::NotSent => true,
                BatchOutcome::Failed(error) => {
                    !error.outcome_unknown
                        && error.status_code == Some(crate::provider::HTTP_TOO_MANY_REQUESTS)
                }
                BatchOutcome::Response(_) => false,
            }
    }

    fn can_share_memory_write(&self, response: &TranslationResponse) -> bool {
        !self.intent.candidate_only
            && self.intent.retranslation_id.is_none()
            && !self.outcome_unknown
            && response.refused_ids.is_empty()
    }
}

struct PaidBatch<'a> {
    key: String,
    groups: Batch<'a>,
    provider_index: Option<usize>,
    remaining_providers: Vec<usize>,
}

struct ReadyBatch<'a> {
    providers: Vec<usize>,
    groups: Batch<'a>,
    failure: ExecutionError,
    recovery_kind: BatchFailureKind,
}

enum Slot {
    Available(usize),
    Busy,
    Exhausted,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProviderFailure {
    RejectedRequest,
    InvalidResponse,
    RetriesExhausted,
}

// Shared by the initial pass and recovery passes, never by separate runs.
pub(super) struct ProviderBatching {
    limit: usize,
    previous: Option<(ProviderFailure, usize)>,
    trial_limit: Option<usize>,
}

impl ProviderBatching {
    pub(super) fn new(provider: &OpenAiProvider) -> Self {
        Self {
            limit: provider.maximum_batch_size(),
            previous: None,
            trial_limit: None,
        }
    }

    fn batch_size(&self, pass_limit: usize) -> usize {
        self.trial_limit.unwrap_or(self.limit).min(pass_limit)
    }

    fn reset(&mut self) {
        self.previous = None;
        self.trial_limit = None;
    }

    fn succeeded(&mut self, keep_trial_limit: bool) {
        if keep_trial_limit && let Some(limit) = self.trial_limit {
            self.limit = limit;
        }
        self.reset();
    }

    fn disable_reason(
        &mut self,
        error: &ProviderError,
        task: &InFlightBatch<'_>,
        retryable: bool,
    ) -> Option<&'static str> {
        let failure = if retryable {
            if task.retries < MAX_BATCH_RETRIES {
                return None;
            }
            ProviderFailure::RetriesExhausted
        } else if error.is_refusal() {
            // Content filters may also return HTTP 400, 403 or 422.
            self.reset();
            return None;
        } else if matches!(error.status_code, Some(401 | 403 | 404))
            || error.diagnostic.code == diagnostic_codes::CONFIGURATION
        {
            return Some("接口不可用");
        } else if matches!(error.status_code, Some(400 | 422)) {
            ProviderFailure::RejectedRequest
        } else if error.is_response_format_error()
            || matches!(
                error.diagnostic.code.as_str(),
                diagnostic_codes::EMPTY_CONTENT | diagnostic_codes::TOOL_CALL
            )
        {
            ProviderFailure::InvalidResponse
        } else {
            // Size limits and truncation still use normal content recovery.
            self.reset();
            return None;
        };
        let size = task.groups.len();
        let previous = self.previous.replace((failure, size));
        let Some((_, first_size)) = previous.filter(|(kind, _)| *kind == failure) else {
            self.trial_limit = None;
            return None;
        };
        if failure == ProviderFailure::RetriesExhausted {
            return Some("连续两批用尽重试次数");
        }
        if task.checking_size {
            return Some("连续多批失败，使用小批次仍未恢复");
        }
        // Outstanding full batches may still fail. Only a request sent with the
        // reduced limit can confirm that shrinking the batch didn't help.
        self.trial_limit
            .get_or_insert(shrink_batch_size(first_size.max(size)));
        None
    }
}

impl<F: FnMut(TranslationProgress)> TranslationRun<'_, F> {
    fn select_slot(&self, route: &[usize]) -> Slot {
        let available = |index: usize| {
            let state = &self.provider_states[index];
            state.in_flight < state.max_concurrency
                && (self.batching[index].trial_limit.is_none() || state.in_flight == 0)
        };
        let mut eligible = route
            .iter()
            .copied()
            .filter(|&index| !self.provider_states[index].disabled)
            .peekable();
        let Some(first) = eligible.peek().copied() else {
            return Slot::Exhausted;
        };
        if first >= self.options.primary_provider_count {
            // The first available backup remains the batch's next choice until it responds.
            return if available(first) {
                Slot::Available(first)
            } else {
                Slot::Busy
            };
        }
        eligible
            .take_while(|&index| index < self.options.primary_provider_count)
            .filter(|&index| available(index))
            .min_by_key(|&index| self.provider_states[index].in_flight)
            .map_or(Slot::Busy, Slot::Available)
    }

    pub(super) async fn execute_batches(
        &mut self,
        groups: Batch<'_>,
        batch_limit: usize,
        edit_store: &EditStore,
        mut state: CommitState,
    ) -> Result<CommitState, ExecutionError> {
        let route: Vec<_> = (0..self.providers.len()).collect();
        let mut groups = groups.into_iter().peekable();
        let mut ready: VecDeque<ReadyBatch<'_>> = VecDeque::new();
        let mut in_flight: HashMap<u64, InFlightBatch<'_>> = HashMap::new();
        let mut join_set = tokio::task::JoinSet::new();
        let mut next_completion = None;
        let mut paid = Vec::new();
        let mut next_task_id: u64 = 0;
        let run_cancel = self.cancellation.child_token();
        let mut stopping_error: Option<ExecutionError> = None;
        let mut last_disabled_reason = None;
        let disabled_signals: Vec<_> = self
            .providers
            .iter()
            .map(|_| CancellationToken::new())
            .collect();

        let failure = 'schedule: loop {
            // A queued result can disable a provider or stop the run before the next request.
            while next_completion.is_none()
                && stopping_error.is_none()
                && !run_cancel.is_cancelled()
            {
                if self.options.candidate_only && !in_flight.is_empty() {
                    break;
                }
                // A pending fallback gets priority when its next provider is available.
                let next_item = if let Some(pos) = ready
                    .iter()
                    .position(|batch| !matches!(self.select_slot(&batch.providers), Slot::Busy))
                {
                    ready.remove(pos)
                } else {
                    match self.select_slot(&route) {
                        Slot::Available(index) => {
                            let batch_size = self.batching[index].batch_size(batch_limit);
                            let batch: Batch = groups.by_ref().take(batch_size).collect();
                            (!batch.is_empty()).then(|| ReadyBatch {
                                providers: route.clone(),
                                groups: batch,
                                failure: ExecutionError::Refused,
                                recovery_kind: BatchFailureKind::Terminal,
                            })
                        }
                        Slot::Exhausted if groups.peek().is_some() && in_flight.is_empty() => {
                            Some(ReadyBatch {
                                providers: Vec::new(),
                                groups: groups.by_ref().collect(),
                                failure: ExecutionError::Invalid(
                                    last_disabled_reason
                                        .clone()
                                        .unwrap_or_else(|| "没有可用的翻译 API。".into()),
                                ),
                                recovery_kind: BatchFailureKind::Terminal,
                            })
                        }
                        _ => None,
                    }
                };

                let Some(mut next) = next_item else {
                    break;
                };
                if let Err(err) =
                    self.apply_manual_edits(&mut next.groups, edit_store, &mut state.issues)
                {
                    stopping_error = Some(err);
                    run_cancel.cancel();
                    break;
                }
                if next.groups.is_empty() {
                    continue;
                }

                let index = match self.select_slot(&next.providers) {
                    Slot::Available(index) => index,
                    Slot::Exhausted => {
                        if let Err(err) = self.fail_batch(
                            next.groups,
                            next.failure,
                            next.recovery_kind,
                            &mut state.issues,
                        ) {
                            stopping_error = Some(err);
                            run_cancel.cancel();
                        }
                        continue;
                    }
                    Slot::Busy => {
                        ready.push_front(next);
                        break;
                    }
                };
                let provider = &self.providers[index];
                let mut remaining_providers = next.providers.clone();
                remaining_providers.retain(|&candidate| candidate != index);
                let scope = self.refusal_scopes[index].clone();

                let mut current = next.groups;
                if !self.options.candidate_only
                    && let Some(keys) = self.journal.refused_units.get(&scope)
                {
                    let (refused, remaining): (Batch, Batch) = current
                        .into_iter()
                        .partition(|group| keys.contains(&self.policy.memory_key(group[0])));
                    if !refused.is_empty() {
                        ready.push_front(ReadyBatch {
                            providers: remaining_providers.clone(),
                            groups: refused,
                            failure: next.failure,
                            recovery_kind: next.recovery_kind,
                        });
                        next.failure = ExecutionError::Refused;
                        next.recovery_kind = BatchFailureKind::Terminal;
                    }
                    current = remaining;
                    if current.is_empty() {
                        continue;
                    }
                }
                let batch_size = self.batching[index].batch_size(batch_limit);
                if current.len() > batch_size {
                    ready.push_front(ReadyBatch {
                        providers: next.providers,
                        groups: current.split_off(batch_size),
                        failure: ExecutionError::Refused,
                        recovery_kind: next.recovery_kind,
                    });
                }

                let units: Vec<_> = current
                    .iter()
                    .map(|group| PendingTranslation {
                        id: group[0].id.clone(),
                        memory_key: self.policy.memory_key(group[0]),
                    })
                    .collect();
                let key = request_key(provider.identity(), &units, self.options);
                if !self.options.candidate_only && self.previously_refused_batch(&key) {
                    let recovery_kind = if current.len() > 1 {
                        BatchFailureKind::Content {
                            batch_size: current.len(),
                        }
                    } else {
                        next.recovery_kind
                    };
                    ready.push_front(ReadyBatch {
                        providers: remaining_providers,
                        groups: current,
                        failure: next.failure,
                        recovery_kind,
                    });
                    continue;
                }
                if self
                    .journal
                    .pending
                    .get(&key)
                    .is_some_and(|receipt| receipt.response.is_some())
                {
                    let batch = PaidBatch {
                        groups: current,
                        provider_index: None,
                        remaining_providers,
                        key,
                    };
                    state = match self.commit_batches(vec![batch], &mut ready, state).await {
                        Ok(next_state) => next_state,
                        Err(err) => break 'schedule err,
                    };
                    continue;
                }

                let intent = TranslationIntent {
                    request_key: key.clone(),
                    provider: provider.identity().into(),
                    sent_at: now(),
                    units,
                    candidate_only: self.options.candidate_only,
                    retranslation_id: self.options.retranslation_id.clone(),
                };
                let receipt = Receipt {
                    request: intent.clone(),
                    response: None,
                    prior_outcome_unknown: false,
                };
                // The same key may have an older unresolved attempt, even after a restart.
                let previously_pending = self.journal.pending.insert(key, receipt).is_some();
                if let Err(err) = self.save_journal() {
                    stopping_error = Some(err);
                    run_cancel.cancel();
                    break;
                }
                self.rate_tracker
                    .get_or_insert_with(|| RateTracker::start(Instant::now()));
                self.provider_states[index].in_flight += 1;
                self.emit(
                    STAGE_TRANSLATING,
                    format!(
                        "正在使用 {}（{}/{}）翻译 {} 条新文本。",
                        provider.display_name(),
                        index + 1,
                        self.providers.len(),
                        intent.units.len()
                    ),
                );

                let task_id = next_task_id;
                next_task_id += 1;
                let feedback = validation_feedback(&intent.units, &state.issues);
                let owned_units: Vec<_> = current.iter().map(|group| group[0].clone()).collect();
                let owned_policy = Arc::clone(self.policy);
                let owned_feedback = feedback.clone();
                let owned_provider = provider.clone();
                let cancel = run_cancel.clone();
                in_flight.insert(
                    task_id,
                    InFlightBatch {
                        groups: current,
                        feedback,
                        provider_index: index,
                        checking_size: self.batching[index].trial_limit.is_some(),
                        remaining_providers,
                        intent,
                        retries: 0,
                        previously_pending,
                        failure: next.failure,
                        recovery_kind: next.recovery_kind,
                        outcome_unknown: false,
                    },
                );
                join_set.spawn(async move {
                    let result = owned_provider
                        .translate_batch(&owned_units, &owned_policy, &owned_feedback, &cancel)
                        .await;
                    (task_id, BatchOutcome::from(result))
                });
            }
            let Some(joined) = next_batch(&mut next_completion, &mut join_set).await else {
                if let Some(err) = stopping_error {
                    return Err(err);
                }
                cancelled(self.cancellation)?;
                return Ok(state);
            };

            let (task_id, result) = match joined {
                Ok(completion) => completion,
                Err(err) => break ExecutionError::Invalid(err.to_string()),
            };
            let mut task = in_flight.remove(&task_id).expect("in-flight batch exists");
            self.provider_states[task.provider_index].in_flight -= 1;
            let provider = &self.providers[task.provider_index];
            let scope = self.refusal_scopes[task.provider_index].clone();

            let clear_on_stop = task.can_clear_on_stop(&result);
            match result {
                BatchOutcome::NotSent => {
                    if clear_on_stop && let Err(err) = self.clear_receipt(&task.intent.request_key)
                    {
                        stopping_error = Some(err);
                        run_cancel.cancel();
                        continue;
                    }
                    if self.cancellation.is_cancelled() {
                        stopping_error.get_or_insert(ExecutionError::Cancelled);
                    } else if !run_cancel.is_cancelled()
                        && self.provider_states[task.provider_index].disabled
                    {
                        if task.outcome_unknown {
                            if let Err(err) = self.fail_batch(
                                task.groups,
                                ExecutionError::Uncertain,
                                BatchFailureKind::Uncertain,
                                &mut state.issues,
                            ) {
                                stopping_error = Some(err);
                                run_cancel.cancel();
                            }
                        } else {
                            ready.push_front(ReadyBatch {
                                providers: task.remaining_providers,
                                groups: task.groups,
                                failure: task.failure,
                                recovery_kind: task.recovery_kind,
                            });
                        }
                    }
                }
                BatchOutcome::Response(response) => {
                    self.batching[task.provider_index]
                        .succeeded(task.checking_size && !response.translations.is_empty());
                    let share_write = task.can_share_memory_write(&response);
                    let message = format!(
                        "{}（{}）已返回 {} 条译文，{} 条拒译。",
                        provider.display_name(),
                        provider.model(),
                        response.translations.len(),
                        response.refused_ids.len()
                    );
                    let key = match self.record_response(
                        &scope,
                        task.intent,
                        response,
                        task.outcome_unknown,
                    ) {
                        Ok(key) => key,
                        Err(err) => {
                            // Earlier receipts remain in the journal for recovery.
                            paid.clear();
                            stopping_error.get_or_insert(err);
                            run_cancel.cancel();
                            continue;
                        }
                    };
                    self.emit(STAGE_TRANSLATING, message);
                    // A refusal or uncertain retry is settled separately. Its receipt must
                    // already be durable if committing the preceding group fails.
                    if !share_write && !paid.is_empty() {
                        state = match self
                            .commit_batches(std::mem::take(&mut paid), &mut ready, state)
                            .await
                        {
                            Ok(next_state) => next_state,
                            Err(err) => break err,
                        };
                    }
                    paid.push(PaidBatch {
                        key,
                        groups: task.groups,
                        provider_index: Some(task.provider_index),
                        remaining_providers: task.remaining_providers,
                    });
                    // Record any success already available before starting a memory write.
                    if share_write && paid.len() < OpenAiProvider::MAX_CONCURRENCY {
                        next_completion = join_set.try_join_next();
                        if matches!(next_completion, Some(Ok((_, BatchOutcome::Response(_))))) {
                            continue;
                        }
                    }
                    state = match self
                        .commit_batches(std::mem::take(&mut paid), &mut ready, state)
                        .await
                    {
                        Ok(next_state) => next_state,
                        Err(err) => break err,
                    };
                }
                BatchOutcome::Failed(error) if error.is_cancelled() => {
                    if self.cancellation.is_cancelled() {
                        stopping_error.get_or_insert(ExecutionError::Cancelled);
                    }
                }
                BatchOutcome::Failed(error) => {
                    task.outcome_unknown |= error.outcome_unknown;
                    self.add_usage(&error.usage);
                    if let Err(err) =
                        self.engine
                            .log_provider_error(&task.intent, task.retries + 1, &error)
                    {
                        stopping_error.get_or_insert(err);
                        run_cancel.cancel();
                        continue;
                    }
                    let mut reason = error.failure_summary();
                    let key = &task.intent.request_key;
                    let sent_len = task.groups.len();
                    let index = task.provider_index;
                    let unusable = provider.unusable_batch_output(&error);
                    let fallback = error.is_refusal()
                        || unusable
                        || error.is_non_retryable_client_error()
                        || matches!(
                            error.diagnostic.code.as_str(),
                            diagnostic_codes::CONFIGURATION | diagnostic_codes::REQUEST_SIZE_LIMIT
                        );
                    if !self.provider_states[index].disabled
                        && let Some(detail) =
                            self.batching[index].disable_reason(&error, &task, !fallback)
                    {
                        self.provider_states[index].disabled = true;
                        disabled_signals[index].cancel();
                        reason = format!("{detail}，本次运行已停用该接口。{reason}");
                        last_disabled_reason = Some(reason.clone());
                        self.emit(
                            "停用翻译 API",
                            format!(
                                "翻译 API「{}」（{}）{reason}。",
                                provider.display_name(),
                                provider.model()
                            ),
                        );
                    }
                    if fallback {
                        let (next_failure, next_recovery) = if error.is_refusal() {
                            if !self.options.candidate_only {
                                self.journal.refusals.insert(
                                    key.clone(),
                                    json!({
                                        "request": task.intent,
                                        "recordedAt": now(),
                                        "diagnostic": error.diagnostic,
                                    }),
                                );
                                if sent_len == 1 {
                                    self.journal
                                        .refused_units
                                        .entry(scope)
                                        .or_default()
                                        .insert(task.intent.units[0].memory_key.clone());
                                }
                            }
                            let kind = if sent_len > 1 {
                                BatchFailureKind::Content {
                                    batch_size: sent_len,
                                }
                            } else {
                                task.recovery_kind
                            };
                            (task.failure, kind)
                        } else if unusable {
                            (
                                ExecutionError::Invalid(format!(
                                    "翻译 API 未返回有效结果。{reason}。"
                                )),
                                BatchFailureKind::Content {
                                    batch_size: sent_len,
                                },
                            )
                        } else {
                            let kind = if !self.provider_states[index].disabled && sent_len > 1 {
                                BatchFailureKind::Content {
                                    batch_size: sent_len,
                                }
                            } else {
                                task.recovery_kind
                            };
                            (ExecutionError::Invalid(reason.clone()), kind)
                        };
                        if !task.outcome_unknown {
                            self.journal.pending.remove(key);
                        }
                        if let Err(err) = self.save_journal() {
                            stopping_error.get_or_insert(err);
                            run_cancel.cancel();
                            continue;
                        }
                        if !self.provider_states[index].disabled {
                            self.emit(
                                "切换翻译 API",
                                format!(
                                    "翻译 API「{}」未返回译文。{reason}。",
                                    provider.display_name()
                                ),
                            );
                        }
                        if task.outcome_unknown {
                            if let Err(err) = self.fail_batch(
                                task.groups,
                                ExecutionError::Uncertain,
                                BatchFailureKind::Uncertain,
                                &mut state.issues,
                            ) {
                                stopping_error = Some(err);
                                run_cancel.cancel();
                            }
                        } else if stopping_error.is_none() && !run_cancel.is_cancelled() {
                            ready.push_front(ReadyBatch {
                                providers: task.remaining_providers,
                                groups: task.groups,
                                failure: next_failure,
                                recovery_kind: next_recovery,
                            });
                        }
                    } else if task.retries == MAX_BATCH_RETRIES
                        || self.provider_states[task.provider_index].disabled
                    {
                        if !task.outcome_unknown {
                            self.journal.pending.remove(key);
                        }
                        if let Err(err) = self.save_journal() {
                            stopping_error.get_or_insert(err);
                            run_cancel.cancel();
                            continue;
                        }
                        if !task.outcome_unknown
                            && stopping_error.is_none()
                            && !run_cancel.is_cancelled()
                            && !task.remaining_providers.is_empty()
                        {
                            ready.push_front(ReadyBatch {
                                providers: task.remaining_providers,
                                groups: task.groups,
                                failure: ExecutionError::Retries(reason),
                                recovery_kind: BatchFailureKind::Network,
                            });
                        } else if let Err(err) = self.fail_batch(
                            task.groups,
                            if task.outcome_unknown {
                                ExecutionError::Uncertain
                            } else {
                                ExecutionError::Retries(reason)
                            },
                            if task.outcome_unknown {
                                BatchFailureKind::Uncertain
                            } else {
                                BatchFailureKind::Network
                            },
                            &mut state.issues,
                        ) {
                            stopping_error.get_or_insert(err);
                            run_cancel.cancel();
                        }
                    } else if stopping_error.is_none() && !run_cancel.is_cancelled() {
                        task.retries += 1;
                        let immediate = error.is_response_format_error();
                        let (stage, timing) = if immediate {
                            ("重试翻译", "立即".to_owned())
                        } else {
                            ("等待重试", format!("{RETRY_DELAY_SECS} 秒后"))
                        };
                        self.provider_states[task.provider_index].in_flight += 1;
                        self.emit(
                            stage,
                            format!(
                                "翻译 API「{}」（{}）请求失败：{reason}。{timing}进行第 {} / {MAX_BATCH_RETRIES} 次重试。",
                                provider.display_name(),
                                provider.model(),
                                task.retries
                            ),
                        );
                        let retry_delay = (!immediate).then(|| self.engine.retry_delay());
                        let new_task_id = next_task_id;
                        next_task_id += 1;
                        let owned_units: Vec<_> =
                            task.groups.iter().map(|group| group[0].clone()).collect();
                        let owned_policy = Arc::clone(self.policy);
                        let owned_feedback = task.feedback.clone();
                        let owned_provider = provider.clone();
                        let cancel = run_cancel.clone();
                        let disabled = disabled_signals[task.provider_index].clone();
                        task.failure = ExecutionError::Retries(reason);
                        task.recovery_kind = if immediate {
                            BatchFailureKind::Content {
                                batch_size: sent_len,
                            }
                        } else {
                            BatchFailureKind::Network
                        };
                        in_flight.insert(new_task_id, task);
                        join_set.spawn(async move {
                            if let Some(delay) = retry_delay {
                                tokio::select! {
                                    biased;
                                    _ = cancel.cancelled() => return (new_task_id, BatchOutcome::NotSent),
                                    _ = disabled.cancelled() => return (new_task_id, BatchOutcome::NotSent),
                                    _ = tokio::time::sleep(delay) => {}
                                }
                            }
                            if disabled.is_cancelled() {
                                return (new_task_id, BatchOutcome::NotSent);
                            }
                            let result = owned_provider
                                .translate_batch(
                                    &owned_units,
                                    &owned_policy,
                                    &owned_feedback,
                                    &cancel,
                                )
                                .await;
                            (new_task_id, BatchOutcome::from(result))
                        });
                    } else if clear_on_stop && let Err(err) = self.clear_receipt(key) {
                        stopping_error = Some(err);
                        run_cancel.cancel();
                    }
                }
            }
        };

        run_cancel.cancel();
        self.settle_remaining_batches(next_completion, &mut join_set, &mut in_flight)
            .await
            .map_err(|err| {
                ExecutionError::Invalid(format!("{failure}。保存其他已返回的翻译回执失败：{err}"))
            })?;
        Err(failure)
    }

    fn clear_receipt(&mut self, key: &str) -> Result<(), ExecutionError> {
        self.journal.pending.remove(key);
        self.save_journal()
    }

    async fn settle_remaining_batches(
        &mut self,
        mut queued: Option<JoinedBatch>,
        tasks: &mut tokio::task::JoinSet<BatchCompletion>,
        in_flight: &mut HashMap<u64, InFlightBatch<'_>>,
    ) -> Result<(), ExecutionError> {
        // commit_batches moves receipts out of memory before writing the shards. Start
        // from the last durable journal so saving late replies cannot erase those receipts.
        let mut reloaded = false;
        let mut last_save = Ok(());
        while let Some(joined) = next_batch(&mut queued, tasks).await {
            let Ok((id, result)) = joined else {
                continue;
            };
            let task = in_flight.remove(&id).expect("in-flight batch exists");
            let response = match result {
                BatchOutcome::Response(response) => Some(response),
                _ if task.can_clear_on_stop(&result) => None,
                _ => continue,
            };
            if !reloaded {
                self.journal = read_json(&self.journal_path)?;
                reloaded = true;
            }
            // Each save includes every change so far, even if a prior save failed.
            last_save = if let Some(response) = response {
                let scope = self.refusal_scopes[task.provider_index].clone();
                self.record_response(&scope, task.intent, response, task.outcome_unknown)
                    .map(|_| ())
            } else {
                self.clear_receipt(&task.intent.request_key)
            };
        }
        last_save
    }

    fn apply_manual_edits(
        &mut self,
        batch: &mut Batch<'_>,
        edit_store: &EditStore,
        issues: &mut Vec<RecordedIssue>,
    ) -> Result<(), ExecutionError> {
        if self.options.candidate_only || self.options.retranslation_id.is_some() {
            return Ok(());
        }
        let mut edited_ids = HashSet::new();
        let mut draft_issues = Vec::new();
        edit_store.read(|edits| -> Result<(), ExecutionError> {
            if edits.entries.is_empty() {
                return Ok(());
            }
            for group in &mut *batch {
                let mut kept = 0;
                for index in 0..group.len() {
                    let unit = group[index];
                    if let Some(edit) = edits.find(unit, &self.policy.settings.target_language) {
                        if !issues.is_empty() {
                            edited_ids.insert(unit.id.as_str());
                        }
                        self.reuse_saved_edit(unit, edit, &mut draft_issues)?;
                    } else {
                        group[kept] = unit;
                        kept += 1;
                    }
                }
                group.truncate(kept);
            }
            Ok(())
        })??;
        let previous_count = issues.len();
        if !edited_ids.is_empty() {
            issues.retain(|issue| {
                issue
                    .unit_id
                    .as_deref()
                    .is_none_or(|id| !edited_ids.contains(id))
            });
        }
        if previous_count != issues.len() || !draft_issues.is_empty() {
            issues.extend(draft_issues);
            self.save_issues(issues)?;
        }
        batch.retain(|group| !group.is_empty());
        Ok(())
    }

    fn fail_batch(
        &mut self,
        groups: Batch<'_>,
        error: ExecutionError,
        recovery_kind: BatchFailureKind,
        issues: &mut Vec<RecordedIssue>,
    ) -> Result<(), ExecutionError> {
        if !self.options.candidate_only {
            for group in &groups {
                let key = self.policy.memory_key(group[0]);
                let all_refused = self.all_active_providers_refused(&key);
                self.recovery.record_failure(
                    &key,
                    recovery_kind,
                    all_refused,
                    self.options.retry_uncertain_requests,
                );
            }
        }
        let units: Vec<_> = groups.into_iter().flatten().collect();
        let code = match error {
            ExecutionError::Refused => ISSUE_PROVIDER_REFUSAL,
            ExecutionError::Uncertain => ISSUE_REQUEST_OUTCOME_UNKNOWN,
            _ => ISSUE_PROVIDER_REQUEST_FAILED,
        };
        let reason = error.to_string();
        mark_failed(&units, self.policy, code, &reason, issues, &mut self.failed);
        self.save_issues(issues)?;
        let action = if self.options.candidate_only {
            "已保存失败记录。"
        } else {
            "继续后续文本。"
        };
        self.emit_failure_changes(
            format!("本批 {} 条文本翻译失败，{action}", units.len()),
            &units,
            &reason,
        );
        if self.options.candidate_only {
            return Err(error);
        }
        Ok(())
    }

    async fn commit_batches<'a>(
        &mut self,
        mut batches: Vec<PaidBatch<'a>>,
        ready: &mut VecDeque<ReadyBatch<'a>>,
        state: CommitState,
    ) -> Result<CommitState, ExecutionError> {
        // The on-disk receipts are cleared only after the whole write succeeds.
        let mut responses = Vec::with_capacity(batches.len());
        let mut batch_meta = Vec::with_capacity(batches.len());
        let mut unresolved_request = None;
        for batch in &mut batches {
            let sent_count = batch.groups.len();
            let Some(Receipt {
                request,
                response: Some(response),
                prior_outcome_unknown,
            }) = self.journal.pending.remove(&batch.key)
            else {
                return Err(ExecutionError::Invalid("翻译回执缺少响应。".into()));
            };
            batch_meta.push((sent_count, prior_outcome_unknown));
            if prior_outcome_unknown {
                unresolved_request = Some((batch.key.clone(), request.clone()));
            } else if !response.refused_ids.is_empty() {
                let (refused, remaining) = std::mem::take(&mut batch.groups)
                    .into_iter()
                    .partition(|group| response.refused_ids.contains(&group[0].id));
                ready.push_front(ReadyBatch {
                    providers: std::mem::take(&mut batch.remaining_providers),
                    groups: refused,
                    failure: ExecutionError::Refused,
                    recovery_kind: BatchFailureKind::Terminal,
                });
                batch.groups = remaining;
            }
            responses.push((request, response));
        }
        let units: Vec<_> = batches
            .iter()
            .flat_map(|batch| batch.groups.iter())
            .flatten()
            .copied()
            .collect();
        let (mut state, outcome) = self
            .engine
            .commit_responses(&units, self.policy, self.options, responses, state)
            .await?;
        let updates = outcome.effective;
        let draft_failed = outcome.draft_failed;
        for (batch, (sent_count, prior_outcome_unknown)) in batches.into_iter().zip(batch_meta) {
            let before_completed = self.completed.len();
            for group in batch.groups {
                let key = self.policy.memory_key(group[0]);
                let mut completed = 0usize;
                let mut model_failed = false;
                for unit in group {
                    if let Some(text) = updates.get(&unit.id) {
                        self.completed.insert(&unit.id, text)?;
                        completed += 1;
                        self.failed.remove(&unit.id);
                    } else {
                        self.failed.insert(unit.id.clone());
                        if draft_failed.contains(&unit.id) {
                            self.recovery.terminal_units.insert(unit.id.clone());
                        } else {
                            model_failed = true;
                        }
                    }
                }
                if !self.options.candidate_only && !prior_outcome_unknown {
                    if model_failed {
                        let all_refused = self.all_active_providers_refused(&key);
                        self.recovery.record_failure(
                            &key,
                            BatchFailureKind::Content {
                                batch_size: sent_count,
                            },
                            all_refused,
                            self.options.retry_uncertain_requests,
                        );
                    } else {
                        self.recovery.record_success(&key);
                    }
                }
                self.cache_hits += completed.saturating_sub(1);
            }
            if let Some(index) = batch.provider_index {
                let delta = self.completed.len() - before_completed;
                self.provider_states[index].completed += delta;
                if let Some(tracker) = &mut self.rate_tracker {
                    tracker.record(Instant::now(), delta);
                }
            }
        }
        if let Some((key, mut request)) = unresolved_request {
            let unresolved: Vec<_> = units
                .iter()
                .copied()
                .filter(|unit| !outcome.settled_keys.contains(&self.policy.memory_key(unit)))
                .collect();
            request
                .units
                .retain(|unit| !outcome.settled_keys.contains(&unit.memory_key));
            if !request.units.is_empty() {
                if !self.options.candidate_only {
                    for unit in &request.units {
                        let all_refused = self.all_active_providers_refused(&unit.memory_key);
                        self.recovery.record_failure(
                            &unit.memory_key,
                            BatchFailureKind::Uncertain,
                            all_refused,
                            self.options.retry_uncertain_requests,
                        );
                    }
                }
                mark_failed(
                    &unresolved,
                    self.policy,
                    ISSUE_REQUEST_OUTCOME_UNKNOWN,
                    &ExecutionError::Uncertain.to_string(),
                    &mut state.issues,
                    &mut self.failed,
                );
                self.save_issues(&state.issues)?;
                self.journal.pending.insert(
                    key,
                    Receipt {
                        request,
                        response: None,
                        prior_outcome_unknown: true,
                    },
                );
            }
        }
        self.save_journal()?;
        self.emit_changes(
            format!(
                "已完成 {} / {} 条文本，失败 {} 条。",
                self.completed.len(),
                self.total,
                self.failed.len()
            ),
            &units,
            updates,
            &state.issues,
        );
        if self.options.candidate_only && units.iter().any(|unit| self.failed.contains(&unit.id)) {
            return Err(ExecutionError::Invalid(
                "部分译文未通过格式检查，有效译文已保存。继续时只重试失败文本。".into(),
            ));
        }
        Ok(state)
    }

    fn record_response(
        &mut self,
        scope: &str,
        intent: TranslationIntent,
        response: TranslationResponse,
        prior_outcome_unknown: bool,
    ) -> Result<String, ExecutionError> {
        self.add_usage(&response.usage);
        if !self.options.candidate_only && !response.refused_ids.is_empty() {
            let refused = self
                .journal
                .refused_units
                .entry(scope.to_owned())
                .or_default();
            refused.extend(
                intent
                    .units
                    .iter()
                    .filter(|unit| response.refused_ids.contains(&unit.id))
                    .map(|unit| unit.memory_key.clone()),
            );
        }
        // Persist the paid response before touching edits or memory shards.
        let key = intent.request_key.clone();
        self.journal.pending.insert(
            key.clone(),
            Receipt {
                request: intent,
                response: Some(response),
                prior_outcome_unknown,
            },
        );
        self.save_journal()?;
        Ok(key)
    }

    fn add_usage(&mut self, usage: &TokenUsage) {
        self.usage.accumulate(usage);
        self.journal.usage.accumulate(usage);
    }

    fn previously_refused_batch(&self, key: &str) -> bool {
        self.journal.refusals.contains_key(key)
            || (self.journal.refusal_task_id.is_none()
                && self
                    .engine
                    .directory
                    .join(LEGACY_RESPONSES_DIR)
                    .join(format!("{key}{LEGACY_REFUSAL_SUFFIX}"))
                    .is_file())
    }
}

fn request_key(
    provider: &str,
    units: &[PendingTranslation],
    options: &TranslationOptions,
) -> String {
    let mut request = json!({"Provider": provider});
    request["Units"] = Value::Array(
        units
            .iter()
            .map(|unit| json!({"Id": unit.id, "Key": unit.memory_key}))
            .collect(),
    );
    let mut key = legacy_json(&request);
    if options.candidate_only {
        key.push_str("\ncandidate");
    }
    if let Some(id) = &options.retranslation_id {
        key.push_str("\nretranslate:");
        key.push_str(id);
    }
    hash_text(&key)
}
