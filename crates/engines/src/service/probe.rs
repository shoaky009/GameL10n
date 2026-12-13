//! Runtime probing, including bounded reads from selected resources.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use gamel10n_translation::files::hash_file;
use serde_json::{Value, json};

use super::{BOUNDED_PROBE_BUDGET, EngineService, hashes};
use crate::{
    AdapterHandle, CancellationToken, EngineError, PackageManifest,
    discovery::{Inventory, resolve_relative},
    protocol::{AdapterRequest, OP_PROBE, ProbeResult},
};

const PROBE_HEADER_BYTES: u64 = 65_536;
const PROBE_MAX_ROUNDS: usize = 4;
const PROBE_MAX_RANGES: usize = 64;
const PROBE_MAX_RANGE_BYTES: u64 = 1024 * 1024;
const PROBE_MAX_TOTAL_BYTES: u64 = 8 * 1024 * 1024;

impl EngineService {
    /// Probe a selected runtime against current logical game inputs.
    pub async fn probe_adapter(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        inputs: &crate::adaptation::AdaptationInputs,
        cancellation: &CancellationToken,
    ) -> Result<Option<ProbeResult>, EngineError> {
        if let Some(package) = adapter.package_directory() {
            let manifest = PackageManifest::load(package)?;
            let inventory = inputs.inventory(Inventory::scan(source)?)?;
            return self
                .probe_bounded_with_inputs(
                    adapter,
                    source,
                    &manifest.resources(&inventory),
                    inputs,
                    cancellation,
                )
                .await;
        }
        if !inputs.files.is_empty() || !inputs.excluded.is_empty() {
            return Err(EngineError::Protocol(
                "该适配器无法对已绑定的制作输入执行探测。".into(),
            ));
        }
        Ok(self
            .execute(
                adapter,
                &AdapterRequest::new(OP_PROBE, source),
                cancellation,
            )
            .await?
            .probe)
    }

    pub async fn probe_bounded(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        cancellation: &CancellationToken,
    ) -> Result<Option<ProbeResult>, EngineError> {
        self.probe_bounded_with_evidence(adapter, source, resources, cancellation)
            .await
            .map(|(probe, _)| probe)
    }

    pub(crate) async fn probe_bounded_with_evidence(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        cancellation: &CancellationToken,
    ) -> Result<(Option<ProbeResult>, Value), EngineError> {
        self.probe_bounded_with_limit(
            adapter,
            source,
            resources,
            &crate::adaptation::AdaptationInputs::default(),
            cancellation,
            BOUNDED_PROBE_BUDGET,
        )
        .await
    }

    pub async fn probe_bounded_with_inputs(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        inputs: &crate::adaptation::AdaptationInputs,
        cancellation: &CancellationToken,
    ) -> Result<Option<ProbeResult>, EngineError> {
        self.probe_inputs_with_evidence(adapter, source, resources, inputs, cancellation)
            .await
            .map(|(probe, _)| probe)
    }

    pub(crate) async fn probe_inputs_with_evidence(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        inputs: &crate::adaptation::AdaptationInputs,
        cancellation: &CancellationToken,
    ) -> Result<(Option<ProbeResult>, Value), EngineError> {
        self.probe_bounded_with_limit(
            adapter,
            source,
            resources,
            inputs,
            cancellation,
            BOUNDED_PROBE_BUDGET,
        )
        .await
    }

    async fn probe_bounded_with_limit(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        inputs: &crate::adaptation::AdaptationInputs,
        cancellation: &CancellationToken,
        limit: Duration,
    ) -> Result<(Option<ProbeResult>, Value), EngineError> {
        let budget = crate::process::ProcessBudget::new(limit);
        self.probe_bounded_with_budget(adapter, source, resources, inputs, cancellation, &budget)
            .await
    }

    pub(super) async fn probe_bounded_with_budget(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        inputs: &crate::adaptation::AdaptationInputs,
        cancellation: &CancellationToken,
        budget: &Arc<crate::process::ProcessBudget>,
    ) -> Result<(Option<ProbeResult>, Value), EngineError> {
        let deadline = cancellation.child_token();
        let operation = crate::process::ProcessBudget::scope(
            Arc::clone(budget),
            self.probe_bounded_inner(adapter, source, resources, inputs, &deadline),
        );
        tokio::pin!(operation);
        tokio::select! {
            result = &mut operation => result,
            () = budget.expired() => {
                deadline.cancel();
                let _ = operation.await;
                Err(EngineError::Timeout)
            }
        }
    }

    async fn probe_bounded_inner(
        &self,
        adapter: &AdapterHandle,
        source: &Path,
        resources: &[String],
        inputs: &crate::adaptation::AdaptationInputs,
        cancellation: &CancellationToken,
    ) -> Result<(Option<ProbeResult>, Value), EngineError> {
        let staged = tempfile::tempdir()?;
        let mut files = Vec::new();
        for relative in resources {
            if cancellation.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            let path = inputs.file(source, relative)?;
            let length = path.metadata()?.len();
            let target = resolve_relative(staged.path(), relative)?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut bytes = Vec::new();
            File::open(path)?
                .take(PROBE_HEADER_BYTES)
                .read_to_end(&mut bytes)?;
            fs::write(target, &bytes)?;
            files.push(json!({"path":relative,"length":length,"headerBytes":bytes.len()}));
        }
        let staged_hashes = hashes(
            staged.path(),
            &files
                .iter()
                .filter_map(|value| value["path"].as_str().map(str::to_owned))
                .collect::<Vec<_>>(),
        )?;
        let header_bytes: u64 = files
            .iter()
            .filter_map(|file| file["headerBytes"].as_u64())
            .sum();
        let mut evidence_ranges: BTreeMap<(String, u64, u64), String> = files
            .iter()
            .filter_map(|file| {
                let path = file["path"].as_str()?;
                Some((
                    (path.to_owned(), 0, file["headerBytes"].as_u64()?),
                    staged_hashes.get(path)?.clone(),
                ))
            })
            .collect();
        let mut request = AdapterRequest::new(OP_PROBE, staged.path());
        request.resource_files = Some(resources.to_vec());
        request.extra.insert("probeFiles".into(), json!(files));
        request.extra.insert(
            "probeReadLimits".into(),
            json!({
                "maximumRounds": PROBE_MAX_ROUNDS,
                "maximumRanges": PROBE_MAX_RANGES,
                "maximumRangeBytes": PROBE_MAX_RANGE_BYTES,
                "maximumTotalBytes": PROBE_MAX_TOTAL_BYTES,
            }),
        );
        let ranges_directory = tempfile::tempdir()?;
        let mut ranges = Vec::new();
        let mut seen = BTreeSet::new();
        let mut total = 0_u64;
        let mut range_hashes: BTreeMap<PathBuf, String> = BTreeMap::new();
        for round in 0..=PROBE_MAX_ROUNDS {
            let response = self.execute(adapter, &request, cancellation).await?;
            if hashes(
                staged.path(),
                &staged_hashes.keys().cloned().collect::<Vec<_>>(),
            )? != staged_hashes
            {
                return Err(EngineError::Rejected("适配器修改了探测输入。".into()));
            }
            for (path, expected) in &range_hashes {
                if hash_file(path).map_err(|error| EngineError::Protocol(error.to_string()))?
                    != *expected
                {
                    return Err(EngineError::Rejected("适配器修改了只读探测片段。".into()));
                }
            }
            if response.probe_reads.is_empty() {
                let ranges = evidence_ranges
                    .iter()
                    .map(|((path, offset, length), hash)| {
                        json!({"path": path, "offset": offset, "length": length, "sha256": hash})
                    })
                    .collect::<Vec<_>>();
                return Ok((
                    response.probe,
                    json!({"ranges": ranges, "readFiles": files.len(), "readBytes": header_bytes + total}),
                ));
            }
            if round == PROBE_MAX_ROUNDS || response.probe.is_some() {
                return Err(EngineError::Protocol(
                    "适配器探测读取轮数或结果冲突。".into(),
                ));
            }
            for range in response.probe_reads {
                if !resources.contains(&range.path)
                    || range.length == 0
                    || range.length > PROBE_MAX_RANGE_BYTES
                    || ranges.len() >= PROBE_MAX_RANGES
                    || total + range.length > PROBE_MAX_TOTAL_BYTES
                    || !seen.insert((range.path.clone(), range.offset, range.length))
                {
                    return Err(EngineError::Protocol(
                        "适配器请求了超出范围、重复或过量的探测片段。".into(),
                    ));
                }
                let path = inputs.file(source, &range.path)?;
                if range
                    .offset
                    .checked_add(range.length)
                    .is_none_or(|end| end > path.metadata().map(|value| value.len()).unwrap_or(0))
                {
                    return Err(EngineError::Protocol("探测片段超出文件长度。".into()));
                }
                let mut stream = File::open(path)?;
                stream.seek(SeekFrom::Start(range.offset))?;
                let mut bytes = vec![0; range.length as usize];
                stream.read_exact(&mut bytes)?;
                let path = ranges_directory
                    .path()
                    .join(format!("range-{}.bin", ranges.len()));
                fs::write(&path, bytes)?;
                let hash =
                    hash_file(&path).map_err(|error| EngineError::Protocol(error.to_string()))?;
                if evidence_ranges
                    .insert(
                        (range.path.clone(), range.offset, range.length),
                        hash.clone(),
                    )
                    .is_some_and(|previous| previous != hash)
                {
                    return Err(EngineError::Rejected("探测期间原资源片段发生变化。".into()));
                }
                range_hashes.insert(path.clone(), hash);
                total += range.length;
                ranges.push(json!({"path":range.path,"offset":range.offset,"length":range.length,"dataPath":path}));
            }
            request.extra.insert("probeRanges".into(), json!(ranges));
        }
        Err(EngineError::Protocol("适配器未完成探测。".into()))
    }
}
