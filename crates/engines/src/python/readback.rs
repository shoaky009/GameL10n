//! Compare freshly extracted units as they arrive. Only an exact, ordered match
//! can stand in for the returned list. Other replies use the full verifier.

use crate::protocol::{AdapterResponse, ExtractionResult};
use gamel10n_translation::TranslationUnit;
use serde::{
    Deserialize, Deserializer,
    de::{
        DeserializeSeed, Error, IgnoredAny, IntoDeserializer, MapAccess, SeqAccess, Visitor,
        value::{MapAccessDeserializer, SeqAccessDeserializer},
    },
};
use std::{collections::BTreeMap, fmt, io::Read, sync::Arc};

pub(crate) struct ExpectedExtraction {
    pub original: Arc<ExtractionResult>,
    pub translations: Option<Arc<BTreeMap<String, String>>>,
}

impl ExpectedExtraction {
    pub(crate) fn original(original: Arc<ExtractionResult>) -> Self {
        Self {
            original,
            translations: None,
        }
    }

    fn text<'a>(&'a self, unit: &'a TranslationUnit) -> &'a str {
        self.translations
            .as_ref()
            .and_then(|texts| texts.get(&unit.id))
            .unwrap_or(&unit.source_text)
    }

    fn matches(&self, index: usize, actual: &TranslationUnit) -> bool {
        let Some(original) = self.original.units.get(index) else {
            return false;
        };
        if self.translations.is_none() {
            return original == actual && !actual.source_text.trim().is_empty();
        }
        actual.id == original.id
            && actual.resource_path == original.resource_path
            && actual.locator == original.locator
            && actual.context == original.context
            && actual.speaker == original.speaker
            && actual.kind == original.kind
            && actual.shared_text_group == original.shared_text_group
            && actual.protected_tokens == original.protected_tokens
            && actual.source_text == self.text(original)
            && !actual.source_text.trim().is_empty()
            && actual
                .protected_tokens
                .iter()
                .flatten()
                .all(|token| actual.source_text.contains(token))
    }

    fn prefix(&self, count: usize) -> Vec<TranslationUnit> {
        let mut units = Vec::with_capacity(self.original.units.len());
        for unit in &self.original.units[..count] {
            let mut copy = unit.clone();
            if let Some(text) = self
                .translations
                .as_ref()
                .and_then(|texts| texts.get(&unit.id))
            {
                copy.source_text.clone_from(text);
            }
            units.push(copy);
        }
        units
    }
}

pub(crate) enum Extracted {
    Full(ExtractionResult),
    Matched(ExpectedExtraction),
}

#[derive(Deserialize)]
#[serde(from = "AdapterResponse")]
pub(crate) struct ReadResponse {
    pub header: AdapterResponse,
    pub extraction: Option<Extracted>,
}

impl From<AdapterResponse> for ReadResponse {
    fn from(mut header: AdapterResponse) -> Self {
        let extraction = header.extraction.take().map(Extracted::Full);
        Self { header, extraction }
    }
}

impl ReadResponse {
    pub(crate) fn into_response(mut self) -> AdapterResponse {
        self.header.extraction = self.extraction.map(|extraction| match extraction {
            Extracted::Full(result) => result,
            Extracted::Matched(expected) => ExtractionResult {
                units: expected.prefix(expected.original.units.len()),
                warnings: expected.original.warnings.clone(),
            },
        });
        self.header
    }

    pub(crate) fn read(
        reader: impl Read,
        expected: Option<ExpectedExtraction>,
    ) -> serde_json::Result<Self> {
        let Some(expected) = expected else {
            return serde_json::from_reader(reader);
        };
        let mut json = serde_json::Deserializer::from_reader(reader);
        let response = json.deserialize_struct("AdapterResponse", &[], expected)?;
        json.end()?;
        Ok(response)
    }
}

// Delegate the protocol envelope to AdapterResponse, passing the expected
// units to the extraction field without buffering any other fields.
struct ResponseFields<M> {
    map: M,
    expected: Option<ExpectedExtraction>,
    extraction: Option<Extracted>,
}

impl<'de, M: MapAccess<'de>> MapAccess<'de> for ResponseFields<M> {
    type Error = M::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, M::Error> {
        while let Some(key) = self.map.next_key::<String>()? {
            if key != "extraction" {
                return seed.deserialize(key.into_deserializer()).map(Some);
            }
            let expected = self
                .expected
                .take()
                .ok_or_else(|| Error::duplicate_field("extraction"))?;
            self.extraction = self.map.next_value_seed(ExtractionSeed(expected))?;
        }
        Ok(None)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, M::Error> {
        self.map.next_value_seed(seed)
    }
}

impl<'de> Visitor<'de> for ExpectedExtraction {
    type Value = ReadResponse;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("struct AdapterResponse")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        AdapterResponse::deserialize(SeqAccessDeserializer::new(seq)).map(Into::into)
    }

    fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
        let mut fields = ResponseFields {
            map,
            expected: Some(self),
            extraction: None,
        };
        let header = AdapterResponse::deserialize(MapAccessDeserializer::new(&mut fields))?;
        Ok(ReadResponse {
            header,
            extraction: fields.extraction,
        })
    }
}

struct ExtractionSeed(ExpectedExtraction);

impl<'de> DeserializeSeed<'de> for ExtractionSeed {
    type Value = Option<Extracted>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ExtractionSeed {
    type Value = Option<Extracted>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("struct ExtractionResult")
    }

    fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        let result = ExtractionResult::deserialize(SeqAccessDeserializer::new(seq))?;
        Ok(Some(Extracted::Full(result)))
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut units = None;
        let mut warnings = None;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "units" if units.is_some() => return Err(Error::duplicate_field("units")),
                "units" => units = Some(map.next_value_seed(Units(&self.0))?),
                "warnings" if warnings.is_some() => return Err(Error::duplicate_field("warnings")),
                "warnings" => warnings = Some(map.next_value::<Vec<String>>()?),
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        let units = units.ok_or_else(|| Error::missing_field("units"))?;
        let warnings = warnings.unwrap_or_default();
        if units.is_none() && warnings == self.0.original.warnings {
            return Ok(Some(Extracted::Matched(self.0)));
        }
        let units = units.unwrap_or_else(|| self.0.prefix(self.0.original.units.len()));
        Ok(Some(Extracted::Full(ExtractionResult { units, warnings })))
    }
}

struct Units<'a>(&'a ExpectedExtraction);

impl<'de> DeserializeSeed<'de> for Units<'_> {
    type Value = Option<Vec<TranslationUnit>>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for Units<'_> {
    type Value = Option<Vec<TranslationUnit>>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a sequence")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut count = 0;
        while let Some(actual) = seq.next_element::<TranslationUnit>()? {
            if !self.0.matches(count, &actual) {
                // Restore only the proven prefix, including translated text. The
                // regular checks handle reordered IDs, blank units and diagnostics.
                let mut units = self.0.prefix(count);
                units.push(actual);
                while let Some(unit) = seq.next_element()? {
                    units.push(unit);
                }
                return Ok(Some(units));
            }
            count += 1;
        }
        Ok((count != self.0.original.units.len()).then(|| self.0.prefix(count)))
    }
}

#[cfg(test)]
mod tests;
