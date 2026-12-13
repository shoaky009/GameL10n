//! Framed workbench pages. Each section carries its own checksum so random reads need only verify one page.
use super::{FixedOutputEncoding, RowState, WorkbenchSummary, validate_text};
use crate::{CoreError, application::CachedAnalysis};
use gamel10n_translation::{TranslationUnit, ValidationIssue};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub(super) const SIZE: usize = 100;
pub(crate) const DATA: &str = "pages.bin";
pub(crate) const INDEX: &str = "pages.idx";
pub(crate) const TEMP_PREFIX: &str = ".workbench-build-";
const MAGIC: &[u8; 8] = b"GL10nP02";
const HEADER_LEN: usize = MAGIC.len() + gamel10n_translation::storage::SHA256_HEX_LEN;
const SECTION_HEADER_LEN: u64 = 12;
const INDEX_ENTRY_LEN: usize = 12;
const FLAG_HAS_MODEL: u8 = 1 << 0;
const FLAG_HAS_SPEAKER: u8 = 1 << 1;
const FLAG_INVALID: u8 = 1 << 2;
const FLAG_FAILED: u8 = 1 << 3;
const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_PRIME: u64 = 0x0100_0000_01b3;

fn invalid() -> CoreError {
    CoreError::DamagedWorkbench("页数据或索引校验失败。".into())
}
fn json_error(error: serde_json::Error) -> CoreError {
    CoreError::DamagedWorkbench(error.to_string())
}
fn encode<T: Serialize>(v: &T) -> Result<Vec<u8>, CoreError> {
    serde_json::to_vec(v).map_err(json_error)
}
fn take<'a>(bytes: &mut &'a [u8], count: usize) -> Result<&'a [u8], CoreError> {
    let (head, tail) = bytes.split_at_checked(count).ok_or_else(invalid)?;
    *bytes = tail;
    Ok(head)
}
fn number(bytes: &mut &[u8]) -> Result<u32, CoreError> {
    Ok(u32::from_le_bytes(
        take(bytes, 4)?.try_into().map_err(|_| invalid())?,
    ))
}
fn put_number(out: &mut Vec<u8>, n: usize) -> Result<(), CoreError> {
    out.extend_from_slice(&u32::try_from(n).map_err(|_| invalid())?.to_le_bytes());
    Ok(())
}
fn put_str(out: &mut Vec<u8>, s: &str) -> Result<(), CoreError> {
    put_number(out, s.len())?;
    out.extend_from_slice(s.as_bytes());
    Ok(())
}
fn get_str<'a>(b: &mut &'a [u8]) -> Result<&'a str, CoreError> {
    let n = number(b)? as usize;
    std::str::from_utf8(take(b, n)?).map_err(|_| invalid())
}

#[derive(Clone, Copy)]
pub(super) struct Field<'a> {
    pub raw: &'a str,
    pub lower: &'a str,
}
impl<'a> Field<'a> {
    fn write(out: &mut Vec<u8>, s: &str) -> Result<(), CoreError> {
        put_str(out, s)?;
        let lower = s.to_lowercase();
        put_str(out, if lower == s { "" } else { &lower })
    }
    fn read(b: &mut &'a [u8]) -> Result<Self, CoreError> {
        let raw = get_str(b)?;
        let lower = get_str(b)?;
        Ok(Self {
            raw,
            lower: if lower.is_empty() { raw } else { lower },
        })
    }
}
pub(super) struct Record<'a> {
    pub id: &'a str,
    pub kind: &'a str,
    pub source: Field<'a>,
    pub model: Field<'a>,
    pub path: Field<'a>,
    pub locator: Field<'a>,
    pub speaker: Field<'a>,
    pub has_model: bool,
    has_speaker: bool,
    pub invalid: bool,
    pub failed: bool,
}
impl<'a> Record<'a> {
    pub fn next(b: &mut &'a [u8]) -> Result<Self, CoreError> {
        let flags = take(b, 1)?[0];
        Ok(Self {
            has_model: flags & FLAG_HAS_MODEL != 0,
            has_speaker: flags & FLAG_HAS_SPEAKER != 0,
            invalid: flags & FLAG_INVALID != 0,
            failed: flags & FLAG_FAILED != 0,
            id: get_str(b)?,
            kind: get_str(b)?,
            source: Field::read(b)?,
            model: Field::read(b)?,
            path: Field::read(b)?,
            locator: Field::read(b)?,
            speaker: Field::read(b)?,
        })
    }
    fn write(
        b: &mut Vec<u8>,
        unit: &TranslationUnit,
        state: &RowState,
        model_invalid: bool,
    ) -> Result<(), CoreError> {
        let mut flags = 0;
        if state.model.is_some() {
            flags |= FLAG_HAS_MODEL;
        }
        if unit.speaker.is_some() {
            flags |= FLAG_HAS_SPEAKER;
        }
        if model_invalid {
            flags |= FLAG_INVALID;
        }
        if state.failure.is_some() {
            flags |= FLAG_FAILED;
        }
        b.push(flags);
        put_str(b, &unit.id)?;
        put_str(b, &unit.kind)?;
        for s in [
            unit.source_text.as_str(),
            state.model.as_deref().unwrap_or_default(),
            &unit.resource_path,
            &unit.locator,
            unit.speaker.as_deref().unwrap_or_default(),
        ] {
            Field::write(b, s)?;
        }
        Ok(())
    }
    fn detail(self, extra: Detail) -> (TranslationUnit, RowState) {
        (
            TranslationUnit {
                id: self.id.into(),
                kind: self.kind.into(),
                source_text: self.source.raw.into(),
                resource_path: self.path.raw.into(),
                locator: self.locator.raw.into(),
                speaker: self.has_speaker.then(|| self.speaker.raw.into()),
                context: extra.context,
                protected_tokens: extra.tokens,
                shared_text_group: extra.shared_text_group,
            },
            RowState {
                model: self.has_model.then(|| self.model.raw.into()),
                failure: extra.failure,
                issues: extra.issues,
                ..Default::default()
            },
        )
    }
}

// The writer borrows the current page. Readers own the data after the input buffer is released.
#[derive(Serialize, Deserialize)]
struct Detail<Text = String, Tokens = Vec<String>, Issues = Vec<ValidationIssue>> {
    context: Text,
    tokens: Option<Tokens>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared_text_group: Option<Text>,
    issues: Issues,
    failure: Option<Text>,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Block {
    search: u64,
    detail: u64,
    end: u64,
}
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Directory {
    pub summary: WorkbenchSummary,
    pub resources: BTreeSet<String>,
    pub kinds: BTreeSet<String>,
    pub blocks: Vec<Block>,
}
pub(crate) struct Pages {
    file: Option<File>,
    path: PathBuf,
    key: String,
    pub(super) directory: Directory,
    pub(super) fixed_output_encoding: Option<FixedOutputEncoding>,
    ids: Vec<(u64, u32)>,
}

fn id_hash(id: &str) -> u64 {
    // Collisions are resolved against the actual ID in the page.
    id.bytes().fold(FNV1A_OFFSET_BASIS, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(FNV1A_PRIME)
    })
}
fn write_section(file: &mut File, bytes: &[u8]) -> Result<(), CoreError> {
    file.write_all(&(bytes.len() as u64).to_le_bytes())?;
    file.write_all(&crc32fast::hash(bytes).to_le_bytes())?;
    file.write_all(bytes)?;
    Ok(())
}
fn read_section(file: &mut File, offset: u64, end: u64) -> Result<Vec<u8>, CoreError> {
    file.seek(SeekFrom::Start(offset))?;
    let mut n = [0; 8];
    read_exact(file, &mut n)?;
    let len = u64::from_le_bytes(n);
    if len
        > end
            .checked_sub(offset)
            .and_then(|s| s.checked_sub(SECTION_HEADER_LEN))
            .ok_or_else(invalid)?
    {
        return Err(invalid());
    }
    let mut digest = [0; 4];
    read_exact(file, &mut digest)?;
    let mut bytes = vec![0; usize::try_from(len).map_err(|_| invalid())?];
    read_exact(file, &mut bytes)?;
    if crc32fast::hash(&bytes) != u32::from_le_bytes(digest) {
        return Err(invalid());
    }
    Ok(bytes)
}
fn read_exact(file: &mut File, bytes: &mut [u8]) -> Result<(), CoreError> {
    file.read_exact(bytes).map_err(|error| match error.kind() {
        io::ErrorKind::UnexpectedEof => invalid(),
        _ => error.into(),
    })
}
fn header(file: &mut File, key: &str) -> Result<(), CoreError> {
    let mut head = [0; HEADER_LEN];
    read_exact(file, &mut head)?;
    if &head[..MAGIC.len()] != MAGIC || head[MAGIC.len()..] != *key.as_bytes() {
        return Err(invalid());
    }
    Ok(())
}
#[derive(Serialize, Deserialize)]
struct PageContext {
    markers: BTreeMap<String, bool>,
    fixed_output_encoding: Option<FixedOutputEncoding>,
}

impl PageContext {
    fn validate(&self, game: &Path) -> Result<(), CoreError> {
        if self.markers.iter().any(|(name, expected)| {
            gamel10n_engines::discovery::resolve_relative(game, name).is_ok_and(|p| p.is_file())
                != *expected
        }) {
            return Err(invalid());
        }
        Ok(())
    }
}

fn read_context(file: &mut File, game: &Path) -> Result<PageContext, CoreError> {
    let end = file.metadata()?.len();
    let offset = file.stream_position()?;
    let context: PageContext =
        serde_json::from_slice(&read_section(file, offset, end)?).map_err(json_error)?;
    context.validate(game)?;
    Ok(context)
}
fn publish(temp: NamedTempFile, path: &Path) -> Result<(), CoreError> {
    temp.as_file().sync_all()?;
    gamel10n_translation::files::persist_temp(temp, path)?;
    Ok(())
}
impl Pages {
    pub(crate) fn build(
        root: &Path,
        key: &str,
        game: &Path,
        analysis: &CachedAnalysis,
        workbench: &super::Workbench,
    ) -> Result<Self, CoreError> {
        let units = &analysis.extraction().units;
        let context = PageContext {
            markers: match analysis {
                CachedAnalysis::Native { markers, .. } => markers.clone(),
                _ => BTreeMap::new(),
            },
            fixed_output_encoding: workbench.fixed_output_encoding,
        };
        context.validate(game)?;
        let mut temp = tempfile::Builder::new()
            .prefix(TEMP_PREFIX)
            .tempfile_in(root)?;
        let file = temp.as_file_mut();
        file.write_all(MAGIC)?;
        file.write_all(key.as_bytes())?;
        file.write_all(&(units.len() as u64).to_le_bytes())?;
        write_section(file, &encode(&context)?)?;
        for (page, chunk) in units.chunks(SIZE).enumerate() {
            let mut search = Vec::new();
            let mut details = Vec::with_capacity(chunk.len());
            for (i, unit) in chunk.iter().enumerate() {
                let state = workbench.state(page * SIZE + i);
                // Page data must still describe the model translation after an edit is undone.
                let issues = if state.edit.is_some() {
                    Cow::Owned(
                        state
                            .model
                            .as_deref()
                            .map(|text| validate_text(unit, text, workbench.fixed_output_encoding))
                            .unwrap_or_default(),
                    )
                } else {
                    Cow::Borrowed(state.issues.as_slice())
                };
                Record::write(&mut search, unit, state, !issues.is_empty())?;
                details.push(Detail {
                    context: unit.context.as_str(),
                    tokens: unit.protected_tokens.as_deref(),
                    shared_text_group: unit.shared_text_group.as_deref(),
                    issues,
                    failure: state.failure.as_deref(),
                });
            }
            write_section(file, &search)?;
            write_section(file, &encode(&details)?)?;
        }
        publish(temp, &root.join(DATA))?;
        Self::reindex(root, key, game)
    }
    pub(crate) fn reindex(root: &Path, key: &str, game: &Path) -> Result<Self, CoreError> {
        let mut file = File::open(root.join(DATA))?;
        header(&mut file, key)?;
        let mut expected = [0; 8];
        read_exact(&mut file, &mut expected)?;
        let context = read_context(&mut file, game)?;
        let len = file.metadata()?.len();
        let mut directory = Directory::default();
        let mut ids = Vec::new();
        let mut pos = file.stream_position()?;
        while pos < len {
            let search = read_section(&mut file, pos, len)?;
            let detail = file.stream_position()?;
            let details: Vec<Detail> =
                serde_json::from_slice(&read_section(&mut file, detail, len)?)
                    .map_err(json_error)?;
            let mut bytes = search.as_slice();
            for _ in &details {
                let record = Record::next(&mut bytes)?;
                ids.push((
                    id_hash(record.id),
                    u32::try_from(ids.len()).map_err(|_| invalid())?,
                ));
                let summary = &mut directory.summary;
                summary.total += 1;
                summary.translated += usize::from(record.has_model);
                summary.invalid += usize::from(record.invalid);
                summary.failed += usize::from(record.failed);
                if !directory.resources.contains(record.path.raw) {
                    directory.resources.insert(record.path.raw.into());
                }
                if !directory.kinds.contains(record.kind) {
                    directory.kinds.insert(record.kind.into());
                }
            }
            let end = file.stream_position()?;
            if !bytes.is_empty()
                || details.is_empty()
                || details.len() > SIZE
                || (end < len && details.len() != SIZE)
            {
                return Err(invalid());
            }
            directory.blocks.push(Block {
                search: pos,
                detail,
                end,
            });
            pos = end;
        }
        if ids.len() as u64 != u64::from_le_bytes(expected) {
            return Err(invalid());
        }
        ids.sort_unstable();
        let meta = encode(&directory)?;
        let mut index =
            Vec::with_capacity(size_of::<u32>() + meta.len() + ids.len() * INDEX_ENTRY_LEN);
        put_number(&mut index, meta.len())?;
        index.extend(meta);
        for (hash, ordinal) in &ids {
            index.extend(hash.to_le_bytes());
            index.extend(ordinal.to_le_bytes());
        }
        let mut temp = tempfile::Builder::new()
            .prefix(TEMP_PREFIX)
            .tempfile_in(root)?;
        temp.write_all(MAGIC)?;
        temp.write_all(key.as_bytes())?;
        write_section(temp.as_file_mut(), &index)?;
        publish(temp, &root.join(INDEX))?;
        Ok(Self {
            file: Some(file),
            path: root.join(DATA),
            key: key.into(),
            directory,
            fixed_output_encoding: context.fixed_output_encoding,
            ids,
        })
    }
    pub(crate) fn open(root: &Path, key: &str, game: &Path) -> Result<Self, CoreError> {
        let mut file = File::open(root.join(DATA))?;
        header(&mut file, key)?;
        let mut expected = [0; 8];
        read_exact(&mut file, &mut expected)?;
        let context = read_context(&mut file, game)?;
        let mut idx = File::open(root.join(INDEX))?;
        header(&mut idx, key)?;
        let len = idx.metadata()?.len();
        let data = read_section(&mut idx, HEADER_LEN as u64, len)?;
        if idx.stream_position()? != len {
            return Err(invalid());
        }
        let mut bytes = data.as_slice();
        let size = number(&mut bytes)? as usize;
        let directory: Directory =
            serde_json::from_slice(take(&mut bytes, size)?).map_err(json_error)?;
        if directory.summary.total as u64 != u64::from_le_bytes(expected)
            || bytes.len() / INDEX_ENTRY_LEN != directory.summary.total
            || !bytes.len().is_multiple_of(INDEX_ENTRY_LEN)
            || directory.blocks.len() != directory.summary.total.div_ceil(SIZE)
            || directory
                .blocks
                .last()
                .map_or(file.stream_position()?, |b| b.end)
                != file.metadata()?.len()
        {
            return Err(invalid());
        }
        let mut ids = Vec::with_capacity(directory.summary.total);
        while !bytes.is_empty() {
            let hash = u64::from_le_bytes(take(&mut bytes, 8)?.try_into().map_err(|_| invalid())?);
            ids.push((hash, number(&mut bytes)?));
        }
        Ok(Self {
            file: Some(file),
            path: root.join(DATA),
            key: key.into(),
            directory,
            fixed_output_encoding: context.fixed_output_encoding,
            ids,
        })
    }
    pub(super) fn open_data(&mut self) -> Result<(), CoreError> {
        if self.file.is_none() {
            let mut file = File::open(&self.path)?;
            header(&mut file, &self.key)?;
            self.file = Some(file);
        }
        Ok(())
    }
    pub(super) fn close_data(&mut self) {
        // Idle sessions must not keep another process from replacing the pages on Windows.
        self.file = None;
    }
    pub(super) fn search_block(&mut self, p: usize) -> Result<Vec<u8>, CoreError> {
        let b = self.directory.blocks.get(p).ok_or_else(invalid)?;
        read_section(self.file.as_mut().ok_or_else(invalid)?, b.search, b.detail)
    }
    fn rows(&mut self, p: usize) -> Result<Vec<(TranslationUnit, RowState)>, CoreError> {
        let search = self.search_block(p)?;
        let b = &self.directory.blocks[p];
        let details: Vec<Detail> = serde_json::from_slice(&read_section(
            self.file.as_mut().ok_or_else(invalid)?,
            b.detail,
            b.end,
        )?)
        .map_err(json_error)?;
        let expected = self
            .directory
            .summary
            .total
            .saturating_sub(p * SIZE)
            .min(SIZE);
        if details.len() != expected {
            return Err(invalid());
        }
        let mut bytes = search.as_slice();
        details
            .into_iter()
            .map(|extra| Ok(Record::next(&mut bytes)?.detail(extra)))
            .collect()
    }
    pub(super) fn find(&mut self, id: &str) -> Result<Option<usize>, CoreError> {
        let hash = id_hash(id);
        let start = self.ids.partition_point(|v| v.0 < hash);
        for i in start..self.ids.len() {
            let (other, n) = self.ids[i];
            if other != hash {
                break;
            }
            let n = n as usize;
            let block = self.search_block(n / SIZE)?;
            let mut bytes = block.as_slice();
            for j in 0..=n % SIZE {
                let r = Record::next(&mut bytes)?;
                if j == n % SIZE && r.id == id {
                    return Ok(Some(n));
                }
            }
        }
        Ok(None)
    }
}

/// Consumes rows in extraction order, retaining at most one decoded page per operation.
#[derive(Default)]
pub(super) struct RowCursor {
    next: usize,
    rows: std::vec::IntoIter<(TranslationUnit, RowState)>,
}

impl RowCursor {
    pub(super) fn take(
        &mut self,
        pages: &mut Pages,
        index: usize,
    ) -> Result<(TranslationUnit, RowState), CoreError> {
        if !(self.next..self.next + self.rows.len()).contains(&index) {
            let page = index / SIZE;
            // Release the unselected tail before allocating the next page.
            self.rows = Default::default();
            self.rows = pages.rows(page)?.into_iter();
            self.next = page * SIZE;
        }
        let row = self.rows.nth(index - self.next).ok_or_else(invalid)?;
        self.next = index + 1;
        Ok(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borrowed_details_keep_the_page_format_and_read_back_as_owned_values() {
        let tokens = ["{name}".to_owned(), "[x]".to_owned()];
        let issues = [ValidationIssue {
            code: "test".into(),
            message: "缺少标记".into(),
            unit_id: Some("42".into()),
        }];
        let encoded = encode(&[
            Detail {
                context: "上下文\n第二行",
                tokens: Some(tokens.as_slice()),
                shared_text_group: Some("line"),
                issues: Cow::Borrowed(issues.as_slice()),
                failure: Some("失败"),
            },
            Detail {
                context: "",
                tokens: None,
                shared_text_group: None,
                issues: Cow::Owned(Vec::new()),
                failure: None,
            },
        ])
        .unwrap();
        let expected = concat!(
            r#"[{"context":"上下文\n第二行","tokens":["{name}","[x]"],"shared_text_group":"line","#,
            r#""issues":[{"code":"test","message":"缺少标记","unitId":"42"}],"failure":"失败"},"#,
            r#"{"context":"","tokens":null,"issues":[],"failure":null}]"#
        );
        assert_eq!(encoded, expected.as_bytes());
        let decoded: Vec<Detail> = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(encode(&decoded).unwrap(), encoded);
    }
}
