//! Executable architectural, dependency, language-boundary, hygiene, and doc-sync invariants.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use gamel10n_engines::vntextpatch::FORMATS;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("resolve repository root")
}

fn collect_files(root: &Path, skip_dirs: &[&str], out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if path.is_dir() {
            if skip_dirs.iter().any(|skip| name.eq_ignore_ascii_case(skip)) {
                continue;
            }
            collect_files(&path, skip_dirs, out);
        } else {
            out.push(path);
        }
    }
}

fn parse_cargo_dependencies(manifest: &str) -> BTreeSet<String> {
    let mut deps = BTreeSet::new();
    let mut in_dep_section = false;
    for raw in manifest.lines() {
        let line = raw.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let section = &line[1..line.len() - 1];
            in_dep_section = section == "dependencies"
                || section == "dev-dependencies"
                || section == "build-dependencies"
                || section.ends_with(".dependencies")
                || section.ends_with(".dev-dependencies")
                || section.ends_with(".build-dependencies");
            continue;
        }
        if !in_dep_section {
            continue;
        }
        if let Some((key, _)) = line.split_once('=') {
            let dep = key.trim().split('.').next().unwrap_or_default().trim();
            if !dep.is_empty() {
                deps.insert(dep.to_owned());
            }
        }
    }
    deps
}

#[test]
fn crate_dependency_dag_and_ui_isolation() {
    let root = repo_root();
    let ui_crates = [
        "slint",
        "slint-build",
        "i-slint-core",
        "i-slint-backend-winit",
        "i-slint-backend-testing",
        "rfd",
        "winit",
        "winsafe",
    ];

    let manifests: BTreeMap<&str, String> = ["translation", "engines", "core", "desktop"]
        .into_iter()
        .map(|name| {
            let path = root.join("crates").join(name).join("Cargo.toml");
            (
                name,
                fs::read_to_string(&path).expect("read crate manifest"),
            )
        })
        .collect();

    let deps: BTreeMap<&str, BTreeSet<String>> = manifests
        .iter()
        .map(|(&name, text)| (name, parse_cargo_dependencies(text)))
        .collect();

    for forbidden in ["gamel10n-engines", "gamel10n-core", "gamel10n-desktop"]
        .into_iter()
        .chain(ui_crates)
    {
        assert!(
            !deps["translation"].contains(forbidden),
            "gamel10n-translation must not depend on {forbidden}"
        );
    }
    for forbidden in ["gamel10n-core", "gamel10n-desktop"]
        .into_iter()
        .chain(ui_crates)
    {
        assert!(
            !deps["engines"].contains(forbidden),
            "gamel10n-engines must not depend on {forbidden}"
        );
    }
    for forbidden in ["gamel10n-desktop"].into_iter().chain(ui_crates) {
        assert!(
            !deps["core"].contains(forbidden),
            "gamel10n-core must not depend on {forbidden}"
        );
    }
    assert!(
        manifests["core"].contains("[[bin]]") && manifests["core"].contains("name = \"gamel10n\""),
        "gamel10n-core must expose standalone CLI binary `gamel10n`"
    );

    let mut all_files = Vec::new();
    collect_files(
        &root,
        &[".git", "target", "artifacts", "third_party", "bin", "obj"],
        &mut all_files,
    );
    for file in all_files {
        if file.extension().and_then(|e| e.to_str()) == Some("slint") {
            let rel = file.strip_prefix(&root).unwrap();
            assert!(
                rel.starts_with(Path::new("crates").join("desktop")),
                ".slint file outside crates/desktop: {}",
                rel.display()
            );
        }
    }
}

#[test]
fn no_database_or_broker_dependencies() {
    let root = repo_root();
    let forbidden = [
        "rusqlite", "sqlx", "diesel", "rocksdb", "sled", "redb", "duckdb", "lapin", "rdkafka",
        "nats", "redis", "zmq",
    ];
    let paths = [
        root.join("Cargo.toml"),
        root.join("crates/translation/Cargo.toml"),
        root.join("crates/engines/Cargo.toml"),
        root.join("crates/core/Cargo.toml"),
        root.join("crates/desktop/Cargo.toml"),
    ];
    for path in paths {
        let text = fs::read_to_string(&path).expect("read Cargo.toml");
        let deps = parse_cargo_dependencies(&text);
        for crate_name in forbidden {
            assert!(
                !deps.contains(crate_name),
                "{} must not depend on forbidden database/broker crate {crate_name}",
                path.display()
            );
        }
    }
}

#[test]
fn language_and_unsafe_ffi_boundaries() {
    let root = repo_root();
    let root_manifest = fs::read_to_string(root.join("Cargo.toml")).expect("read root Cargo.toml");
    assert!(
        root_manifest.contains("unsafe_code = \"deny\"")
            || root_manifest.contains("unsafe_code = \"forbid\""),
        "workspace lints in Cargo.toml must deny or forbid unsafe_code"
    );
    for entrypoint in [
        "crates/translation/src/lib.rs",
        "crates/engines/src/lib.rs",
        "crates/core/src/lib.rs",
        "crates/core/src/main.rs",
    ] {
        let content = fs::read_to_string(root.join(entrypoint)).expect("read crate entrypoint");
        assert!(
            content.contains("#![forbid(unsafe_code)]"),
            "{entrypoint} must declare #![forbid(unsafe_code)]"
        );
    }

    for crate_name in ["translation", "engines", "core", "desktop"] {
        let path = root.join("crates").join(crate_name).join("Cargo.toml");
        let manifest = fs::read_to_string(path).expect("read crate manifest");
        assert!(
            manifest.lines().any(|line| line.trim() == "[lints]")
                && manifest.lines().any(|line| line.trim() == "workspace = true"),
            "{crate_name} must inherit the workspace lints"
        );
    }

    let mut scoped_files = Vec::new();
    for dir in ["crates", "tools", "adapters"] {
        collect_files(
            &root.join(dir),
            &["target", "bin", "obj", "__pycache__", ".git"],
            &mut scoped_files,
        );
    }
    let disallowed_c_exts = ["c", "cc", "cpp", "cxx", "h", "hpp"];
    for file in scoped_files {
        let rel = file.strip_prefix(&root).unwrap();
        let ext = file
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        assert!(
            !disallowed_c_exts.contains(&ext.as_str()),
            "C/C++ source is not permitted in crates/tools/adapters: {}",
            rel.display()
        );
        if ext == "cs" || ext == "csproj" {
            assert!(
                rel.starts_with(Path::new("tools").join("GameL10n.VnTextPatch")),
                "C# files must stay confined to tools/GameL10n.VnTextPatch: {}",
                rel.display()
            );
        }
        if rel.starts_with("adapters") {
            assert!(
                ext != "rs" && ext != "cs" && ext != "csproj",
                "adapters/ must not contain Rust or C# source: {}",
                rel.display()
            );
        }
    }
}

#[test]
fn packaging_and_workspace_hygiene() {
    let root = repo_root();
    let gitignore = fs::read_to_string(root.join(".gitignore")).expect("read .gitignore");
    assert!(gitignore.lines().any(|l| l.trim() == "target/"));
    assert!(gitignore.lines().any(|l| l.trim() == "/artifacts/"));

    for script_rel in ["scripts/publish.ps1", "scripts/publish_unix.py"] {
        let content = fs::read_to_string(root.join(script_rel)).expect("read publish script");
        for forbidden in ["llm/", ".agents/"] {
            assert!(
                !content.contains(forbidden),
                "{script_rel} must not package {forbidden}"
            );
        }
    }

    let mut crate_rs = Vec::new();
    collect_files(&root.join("crates"), &["target"], &mut crate_rs);
    for file in crate_rs {
        if file.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let text = fs::read_to_string(&file).expect("read crate source");
        for line in text.lines() {
            if line.contains("include_str!") || line.contains("include_bytes!") {
                assert!(
                    !line.contains("llm/") && !line.contains(".agents/"),
                    "{} must not embed agent-only files into runtime binary",
                    file.strip_prefix(&root).unwrap().display()
                );
            }
        }
    }

    let mut docs_and_scripts = Vec::new();
    collect_files(&root.join("docs"), &[], &mut docs_and_scripts);
    collect_files(
        &root.join("scripts"),
        &["__pycache__"],
        &mut docs_and_scripts,
    );
    for file in docs_and_scripts {
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        assert!(
            !text.contains("target/scripts/"),
            "{} must not reference temporary target/scripts/ entrypoints",
            file.strip_prefix(&root).unwrap().display()
        );
    }
}

fn extract_markdown_links(markdown: &str) -> Vec<String> {
    let mut links = Vec::new();
    let bytes = markdown.as_bytes();
    let mut i = 0;
    let mut in_fence = false;
    while i < bytes.len() {
        if (i == 0 || bytes[i - 1] == b'\n') && bytes[i..].starts_with(b"```") {
            in_fence = !in_fence;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if !in_fence && bytes[i] == b']' && i + 1 < bytes.len() && bytes[i + 1] == b'(' {
            let start = i + 2;
            let mut end = start;
            let mut depth = 1usize;
            while end < bytes.len() && depth > 0 {
                match bytes[end] {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    b'\n' => break,
                    _ => {}
                }
                if depth > 0 {
                    end += 1;
                }
            }
            if depth == 0 {
                links.push(markdown[start..end].trim().to_owned());
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    links
}

#[test]
fn docs_links_and_engine_index_are_valid() {
    let root = repo_root();
    let mut md_files = vec![root.join("README.md")];
    let agents = root.join("AGENTS.md");
    if agents.is_file() {
        md_files.push(agents);
    }
    collect_files(&root.join("docs"), &[], &mut md_files);
    md_files.retain(|p| p.extension().and_then(|e| e.to_str()) == Some("md"));

    for file in &md_files {
        let text = fs::read_to_string(file).expect("read markdown");
        for target in extract_markdown_links(&text) {
            if target.is_empty()
                || target.starts_with("http://")
                || target.starts_with("https://")
                || target.starts_with('#')
                || target.starts_with("mailto:")
            {
                continue;
            }
            let rel_path = target.split('#').next().unwrap_or_default();
            if rel_path.is_empty() {
                continue;
            }
            let resolved = file.parent().unwrap().join(rel_path);
            assert!(
                resolved.exists(),
                "broken markdown link in {}: `{target}`",
                file.strip_prefix(&root).unwrap().display()
            );
        }
    }

    let adapters_readme =
        fs::read_to_string(root.join("docs/adapters/README.md")).expect("read adapters README");
    let mut engine_docs = Vec::new();
    collect_files(&root.join("docs/adapters/engines"), &[], &mut engine_docs);
    for doc in engine_docs {
        if doc.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let name = doc.file_name().unwrap().to_str().unwrap();
        let needle = format!("engines/{name}");
        assert!(
            adapters_readme.contains(&needle),
            "docs/adapters/engines/{name} must be linked from docs/adapters/README.md"
        );
    }

    let vntextpatch_doc = fs::read_to_string(root.join("docs/adapters/engines/vntextpatch.md"))
        .expect("read vntextpatch.md");
    for format_key in FORMATS {
        let needle = format!("`{format_key}`");
        assert!(
            vntextpatch_doc.contains(&needle),
            "docs/adapters/engines/vntextpatch.md is missing registered format key {needle}"
        );
    }
}
