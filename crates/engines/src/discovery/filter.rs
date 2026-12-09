use super::{
    DiscoveryDescriptor, FileRule, Inventory, RULE_FILE_LIMIT, Recognition, RecognitionStatus,
    glob_match, validate_pattern,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::PathBuf,
};

enum PatternBucket<'a> {
    Path(&'a str),
    Name(&'a str),
    Extension(&'a str),
}

/// A single indexable condition implied by a valid pattern.
fn pattern_bucket(normalized: &str) -> Option<PatternBucket<'_>> {
    let name = normalized.rsplit('/').next().unwrap_or(normalized);
    if !normalized.contains(['*', '?']) {
        return Some(PatternBucket::Path(normalized));
    }
    if !name.contains(['*', '?']) {
        return Some(PatternBucket::Name(name));
    }
    let (_, extension) = name.rsplit_once('.')?;
    (!extension.contains(['*', '?'])).then_some(PatternBucket::Extension(extension))
}

/// Static package selection over one immutable view of the game's original resources.
pub struct DiscoveryFilter<'a, F> {
    inventory: &'a Inventory,
    paths: HashMap<String, Vec<usize>>,
    names: HashMap<String, Vec<usize>>,
    extensions: HashMap<String, Vec<usize>>,
    patterns: HashMap<String, Vec<usize>>,
    rules: HashMap<FileRule, bool>,
    resolve: F,
}

impl<'a, F: Fn(&str) -> Option<PathBuf>> DiscoveryFilter<'a, F> {
    pub fn new(inventory: &'a Inventory, resolve: F) -> Self {
        let mut filter = Self {
            inventory,
            paths: HashMap::new(),
            names: HashMap::new(),
            extensions: HashMap::new(),
            patterns: HashMap::new(),
            rules: HashMap::new(),
            resolve,
        };
        for (index, file) in inventory.files.iter().enumerate() {
            let path = file.path.replace('\\', "/").to_lowercase();
            let name = path.rsplit('/').next().unwrap_or(&path);
            if let Some((_, extension)) = name.rsplit_once('.') {
                filter
                    .extensions
                    .entry(extension.into())
                    .or_default()
                    .push(index);
            }
            filter.names.entry(name.into()).or_default().push(index);
            filter.paths.entry(path).or_default().push(index);
        }
        filter
    }

    fn matching_files(&mut self, pattern: &str) -> &[usize] {
        self.patterns.entry(pattern.into()).or_insert_with(|| {
            let normalized = pattern.replace('\\', "/").to_lowercase();
            let bucket = pattern_bucket(&normalized).map(|bucket| match bucket {
                PatternBucket::Path(path) => self.paths.get(path),
                PatternBucket::Name(name) => self.names.get(name),
                PatternBucket::Extension(extension) => self.extensions.get(extension),
            });
            let matches = |&index: &usize| glob_match(pattern, &self.inventory.files[index].path);
            match bucket {
                Some(Some(indices)) => indices
                    .iter()
                    .copied()
                    .filter(matches)
                    .take(RULE_FILE_LIMIT + 1)
                    .collect(),
                Some(None) => Vec::new(),
                None => (0..self.inventory.files.len())
                    .filter(matches)
                    .take(RULE_FILE_LIMIT + 1)
                    .collect(),
            }
        })
    }

    fn allows_rule(&mut self, rule: &FileRule) -> bool {
        if let Some(result) = self.rules.get(rule) {
            return *result;
        }
        let mut indices = Vec::new();
        for pattern in &rule.patterns {
            indices.extend_from_slice(self.matching_files(pattern));
        }
        indices.sort_unstable();
        indices.dedup();
        let status = self.inventory.matching_rule_files(
            rule,
            &mut 0,
            &self.resolve,
            indices.into_iter().map(|i| &self.inventory.files[i]),
        );
        let allowed = status != RecognitionStatus::NoMatch;
        self.rules.insert(rule.clone(), allowed);
        allowed
    }

    pub fn allows(
        &mut self,
        files: &[String],
        patterns: &[String],
        recognition: Option<&Recognition>,
    ) -> bool {
        if !self.inventory.complete {
            return true;
        }
        if let Some(recognition) = recognition
            && recognition.validate().is_ok()
            && !recognition
                .required
                .iter()
                .all(|rule| self.allows_rule(rule))
        {
            return false;
        }
        if patterns.is_empty() {
            files.is_empty()
                || files
                    .iter()
                    .any(|path| self.paths.contains_key(&path.to_lowercase()))
        } else {
            patterns.iter().any(|pattern| {
                validate_pattern(pattern).is_err() || !self.matching_files(pattern).is_empty()
            })
        }
    }
}

/// Discovery declaration associated with one published adapter version.
pub struct DiscoveryPackage {
    pub family: String,
    pub version: String,
    pub descriptor: Option<DiscoveryDescriptor>,
}

/// Each bucket is an alternative for one necessary condition. A package with no
/// indexable condition is still checked against its full declaration.
#[derive(Default)]
pub struct DiscoveryRoutes {
    packages: Vec<DiscoveryPackage>,
    buckets: HashMap<String, Vec<usize>>,
    fallback: Vec<usize>,
}

fn bucket(pattern: &str) -> Option<String> {
    validate_pattern(pattern).ok()?;
    let normalized = pattern.replace('\\', "/").to_lowercase();
    match pattern_bucket(&normalized)? {
        PatternBucket::Path(path) => Some(path.rsplit('/').next()?.into()),
        PatternBucket::Name(name) => Some(name.into()),
        PatternBucket::Extension(extension) => Some(format!(".{extension}")),
    }
}

fn buckets(descriptor: &DiscoveryDescriptor) -> Option<Vec<String>> {
    let keys = |patterns: &[String]| {
        if patterns.is_empty() {
            return None;
        }
        patterns
            .iter()
            .map(|p| bucket(p))
            .collect::<Option<Vec<_>>>()
    };
    if let Some(recognition) = &descriptor.recognition
        && recognition.validate().is_ok()
        && let Some(keys) = recognition
            .required
            .iter()
            .find_map(|rule| keys(&rule.patterns))
    {
        return Some(keys);
    }
    if descriptor.resource_patterns.is_empty() {
        keys(&descriptor.resource_files)
    } else {
        keys(&descriptor.resource_patterns)
    }
}

impl DiscoveryRoutes {
    pub fn new(
        packages: impl IntoIterator<Item = DiscoveryPackage>,
    ) -> Self {
        let mut routes = Self::default();
        for package in packages {
            let number = routes.packages.len();
            match package.descriptor.as_ref().and_then(buckets) {
                Some(keys) => {
                    for key in keys {
                        routes.buckets.entry(key).or_default().push(number);
                    }
                }
                None => routes.fallback.push(number),
            }
            routes.packages.push(package);
        }
        routes
    }

    pub fn select(
        &self,
        inventory: &Inventory,
        resolve: impl Fn(&str) -> Option<PathBuf>,
    ) -> BTreeMap<String, BTreeSet<String>> {
        let mut filter = DiscoveryFilter::new(inventory, resolve);
        let mut candidates: HashSet<usize> = self.fallback.iter().copied().collect();
        if inventory.complete {
            for name in filter.names.keys() {
                if let Some(indices) = self.buckets.get(name) {
                    candidates.extend(indices);
                }
            }
            for extension in filter.extensions.keys() {
                if let Some(indices) = self.buckets.get(&format!(".{extension}")) {
                    candidates.extend(indices);
                }
            }
        } else {
            candidates.extend(0..self.packages.len());
        }
        let mut matches = BTreeMap::<_, BTreeSet<_>>::new();
        let mut candidates: Vec<_> = candidates.into_iter().collect();
        candidates.sort_unstable();
        for index in candidates {
            let package = &self.packages[index];
            if package.descriptor.as_ref().is_none_or(|d| {
                filter.allows(
                    &d.resource_files,
                    &d.resource_patterns,
                    d.recognition.as_ref(),
                )
            }) {
                matches
                    .entry(package.family.clone())
                    .or_default()
                    .insert(package.version.clone());
            }
        }
        matches
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn package_routes_preserve_all_candidates_allowed_by_discovery_filter() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path();
        fs::create_dir(game.join("Data")).unwrap();
        fs::write(game.join("Data/STORY.ARC"), b"resource").unwrap();
        fs::write(game.join("game.exe"), b"MZ").unwrap();
        let mut inventory = Inventory::scan(game).unwrap();
        let descriptors = [
            json!({"resourcePatterns": ["**/*.ARC"]}),
            json!({"resourceFiles": ["data/story.arc"]}),
            json!({"resourcePatterns": ["**/st?ry.*"]}),
            json!({"resourcePatterns": ["**/missing.arc"]}),
            json!({"resourcePatterns": ["/invalid", "**/missing.arc"]}),
            json!({
                "recognition": {
                    "schemaVersion": 1,
                    "required": [
                        {"patterns": ["**/*"]},
                        {"patterns": ["game.exe", "**/missing.arc"]}
                    ]
                }
            }),
            json!({
                "recognition": {
                    "schemaVersion": 2,
                    "required": [{"patterns": ["**/missing.arc"]}]
                }
            }),
            json!({
                "recognition": {
                    "schemaVersion": 1,
                    "hints": [{"patterns": ["**/missing.arc"]}]
                }
            }),
        ];
        let packages = descriptors
            .iter()
            .enumerate()
            .map(|(index, metadata)| DiscoveryPackage {
                family: "engine.fixture".into(),
                version: format!("v{index}"),
                descriptor: Some(serde_json::from_value(metadata.clone()).unwrap()),
            });
        let routes = DiscoveryRoutes::new(packages);
        for complete in [true, false] {
            inventory.complete = complete;
            let resolve = |path: &str| Some(game.join(path));
            let expected = routes
                .packages
                .iter()
                .filter_map(|package| {
                    let descriptor = package.descriptor.as_ref().unwrap();
                    DiscoveryFilter::new(&inventory, resolve)
                        .allows(
                            &descriptor.resource_files,
                            &descriptor.resource_patterns,
                            descriptor.recognition.as_ref(),
                        )
                        .then_some(package.version.clone())
                })
                .collect::<BTreeSet<_>>();
            assert_eq!(routes.select(&inventory, resolve)["engine.fixture"], expected);
        }
    }

    #[test]
    fn indexed_rules_keep_every_possible_match_from_the_full_scan() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path();
        fs::create_dir(game.join("Data")).unwrap();
        fs::write(game.join("Data/STORY.ARC"), b"headTAIL").unwrap();
        fs::write(game.join("game.exe"), b"MZ").unwrap();
        let mut inventory = Inventory::scan(game).unwrap();
        let declarations = [
            json!({"required":[{"patterns":["absent","**/Story.Arc"],"minimumSize":8,
                "signatures":[{"offset":0,"hex":"68656164"},{"origin":"end","offset":0,"hex":"5441494c"}]}]}),
            json!({"required":[{"patterns":["**/missing.arc"]}]}),
            json!({"hints":[{"patterns":["**/missing.arc"]}]}),
            json!({"required":[{"patterns":["**/st?ry.*"],"maximumSize":7}]}),
            json!({"required":[{"patterns":["**/*.ARC"],"signatures":[{"offset":0,"hex":"424144"}]}]}),
            json!({"required":[{"patterns":["missing","**/*"]},{"patterns":["*.exe"]}]}),
        ];
        for complete in [true, false] {
            inventory.complete = complete;
            for readable in [true, false] {
                let resolve = |p: &str| readable.then(|| game.join(p));
                let mut filter = DiscoveryFilter::new(&inventory, resolve);
                for declaration in &declarations {
                    let mut json = declaration.clone();
                    json["schemaVersion"] = json!(1);
                    let rule: Recognition = serde_json::from_value(json).unwrap();
                    let reference = inventory.recognize_with(Some(&rule), &resolve).0;
                    assert_eq!(
                        filter.allows(&[], &[], Some(&rule)),
                        !complete || reference != RecognitionStatus::NoMatch,
                        "{declaration}"
                    );
                }
                assert!(filter.allows(&[], &["*.exe".into()], None));
            }
        }
    }
}
