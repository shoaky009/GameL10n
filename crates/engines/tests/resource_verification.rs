use std::{fs, path::PathBuf};

use gamel10n_engines::{
    AdapterHandle, CancellationToken, EngineService, ToolPaths, protocol::AdapterRequest,
};
use gamel10n_translation::files::hash_file;

const ADAPTER: &str = r#"import json,sys
from pathlib import Path
r=json.load(sys.stdin);root=Path(r['sourceDirectory']);op=r['operation']
data=json.loads((root/'text.json').read_text(encoding='utf8'))
out={'protocolVersion':1,'success':True}
if op=='probe':
 out['probe']={'engineId':'fixture','adapterId':'engine.fixture','adapterVersion':'1','description':'fixture','requiredFiles':['text.json'],'warnings':[]}
elif op=='extract':
 out['extraction']={'units':[{'id':str(i),'resourcePath':'text.json','locator':str(i),'sourceText':v,'context':'stable context','kind':'dialogue'} for i,v in enumerate(data)],'warnings':[]}
elif op=='build':
 target=Path(r['outputDirectory']);target.mkdir(parents=True,exist_ok=True)
 translations=json.loads(Path(r['translationsFile']).read_text(encoding='utf8')) if r.get('translationsFile') else r.get('translations',{})
 changed=[translations.get(str(i),v) for i,v in enumerate(data)]
 (target/'text.json').write_bytes((root/'text.json').read_bytes() if changed==data else json.dumps(changed,ensure_ascii=False).encode('utf8'))
 out['build']={'files':['text.json'],'warnings':[]}
elif op=='validate':out['validation']={'passed':True,'issues':[],'runtimeStatus':'not-tested'}
print(json.dumps(out,ensure_ascii=False))
"#;

fn service(shared: PathBuf) -> EngineService {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    EngineService::new(&root, ToolPaths::development()).with_shared_directory(shared)
}

#[tokio::test]
async fn file_readback_preserves_the_same_verdict_and_diagnostics_as_stdout() {
    let fixture = tempfile::tempdir().unwrap();
    let service = service(fixture.path().join("shared"));
    let game = fixture.path().join("source");
    fs::create_dir(&game).unwrap();
    let before = r#"["one","two","three","four"]"#;
    fs::write(game.join("text.json"), before).unwrap();
    for (change, passed) in [
        ("pass", true),
        ("units[-1], units[-2] = units[-2], units[-1]", true),
        ("units[-1]['context'] = 'another context'", true),
        ("units.pop()", false),
        ("units.append(dict(units[-1], id='extra'))", false),
        ("units[-1]['sourceText'] = 'wrong'", false),
        ("units[-1]['sourceText'] = '  '", false),
        ("units[-1]['id'] = units[-2]['id']", false),
        ("units[-1]['protectedTokens'] = ['<missing>']", false),
        ("units[-1]['speaker'] = 'different'", false),
    ] {
        let mut outcomes = Vec::new();
        for output in [
            "print(payload)",
            "Path(r['responseFile']).write_text(payload, encoding='utf8')",
        ] {
            let run = tempfile::tempdir_in(fixture.path()).unwrap();
            let entry = run.path().join("adapter.py");
            let script = ADAPTER.replace(
                "print(json.dumps(out,ensure_ascii=False))",
                &format!(
                    r#"if op == 'extract' and root.name != 'source':
 units = out['extraction']['units']
 {change}
payload = json.dumps(out, ensure_ascii=False)
{output}"#
                ),
            );
            fs::write(&entry, script).unwrap();
            let adapter = AdapterHandle::Python {
                entry,
                package_directory: None,
                id: "fixture".into(),
                version: "1".into(),
            };
            let result = service
                .verify(
                    &adapter,
                    &game,
                    &["text.json".into()],
                    &run.path().join("verify"),
                    &[],
                    &CancellationToken::new(),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(result.passed, passed, "{change}, {output}: {result:?}");
            outcomes.push((result.issues, result.diagnostics));
        }
        assert_eq!(outcomes[0], outcomes[1], "{change}");
    }
    assert_eq!(fs::read(game.join("text.json")).unwrap(), before.as_bytes());
}

#[tokio::test]
async fn roundtrip_verification_respects_shared_text_fields() {
    let fixture = tempfile::tempdir().unwrap();
    let service = service(fixture.path().join("shared"));
    assert!(
        service.tools.python().is_file(),
        "portable Python is required"
    );
    let adapter_source = r#"import json,sys
from pathlib import Path
r=json.load(sys.stdin);root=Path(r['sourceDirectory']);op=r['operation']
data=json.loads((root/'text.json').read_text(encoding='utf8'))
fields=[0,0,1,1,2,3]
out=dict(protocolVersion=1,success=True)
if op=='probe':
    out['probe']=dict(engineId='fixture',adapterId='engine.fixture',adapterVersion='1',description='fixture',requiredFiles=['text.json'])
elif op=='extract':
    units=[]
    for i,field in enumerate(fields):
        unit=dict(id=str(i),resourcePath='text.json',locator=str(i),sourceText=data[field],context='stable',kind='name' if field<2 else 'dialogue')
        if field<2:
            unit['sharedTextGroup']=str(field)
        units.append(unit)
    out['extraction']=dict(units=units)
elif op=='build':
    translations=json.loads(Path(r['translationsFile']).read_text(encoding='utf8')) if r.get('translationsFile') else r.get('translations',{})
    changed=[]
    for field,text in enumerate(data):
        expected={translations.get(str(i),text) for i,value in enumerate(fields) if value==field}
        assert len(expected)==1, 'conflicting physical-field translations'
        changed.append(expected.pop())
    target=Path(r['outputDirectory'])/'text.json'
    target.write_bytes((root/'text.json').read_bytes() if changed==data else json.dumps(changed,ensure_ascii=False).encode('utf8'))
    out['build']=dict(files=['text.json'])
elif op=='validate':
    out['validation']=dict(passed=True,issues=[],runtimeStatus='not-tested')
print(json.dumps(out,ensure_ascii=False))
"#;
    for (case, script, should_pass) in [
        ("valid", adapter_source.to_owned(), true),
        (
            "changed-group",
            adapter_source.replace(
                "unit['sharedTextGroup']=str(field)",
                "unit['sharedTextGroup']=str(field) if root.name=='source' else 'changed-'+str(field)",
            ),
            false,
        ),
        (
            "different-source",
            adapter_source.replace(
                "sourceText=data[field]",
                "sourceText='different' if i==1 else data[field]",
            ),
            false,
        ),
    ] {
        let directory = fixture.path().join(case);
        let source = directory.join("source");
        fs::create_dir_all(&source).unwrap();
        let original = r#"["name","name","dialogue","dialogue"]"#;
        fs::write(source.join("text.json"), original).unwrap();
        let entry = directory.join("adapter.py");
        fs::write(&entry, script).unwrap();
        let adapter = AdapterHandle::Python {
            entry,
            package_directory: None,
            id: "engine.fixture".into(),
            version: "1".into(),
        };
        let token = CancellationToken::new();
        let mut request = AdapterRequest::new("probe", &source);
        request.resource_files = Some(vec!["text.json".into()]);
        let probe = service
            .execute(&adapter, &request, &token)
            .await
            .unwrap()
            .probe
            .unwrap();
        let verification = directory.join("verification");
        let result = service
            .verify_probed(
                &adapter,
                &source,
                &probe,
                &verification,
                &[],
                &token,
                None,
            )
            .await
            .unwrap();
        assert_eq!(result.passed, should_pass, "{case}: {result:?}");
        if should_pass {
            let values = |stage: &str| {
                serde_json::from_slice::<Vec<String>>(
                    &fs::read(verification.join(stage).join("text.json")).unwrap(),
                )
                .unwrap()
            };
            let partial = values("partial");
            assert_ne!(partial[0], "name");
            assert_eq!(partial[1], "name");
            assert_ne!(partial[2], "dialogue");
            assert_eq!(partial[3], "dialogue");
            let full = values("changed");
            assert_ne!(full[0], full[1]);
            assert_ne!(full[2], full[3]);
        } else if case == "changed-group" {
            assert!(result.issues.iter().any(|issue| {
                issue.field_differences.iter().any(|field| field.field == "sharedTextGroup")
            }), "{result:?}");
        }
        assert_eq!(fs::read(source.join("text.json")).unwrap(), original.as_bytes());
    }
}

#[tokio::test]
async fn unchanged_build_opt_in_preserves_translation_checks_and_original_bytes() {
    let fixture = tempfile::tempdir().expect("fixture");
    let service = service(fixture.path().join("shared"));
    assert!(
        service.tools.python().is_file(),
        "portable Python is required"
    );
    for (case, accepts_unchanged, corrupt_original) in [
        ("legacy", false, false),
        ("unchanged", true, false),
        ("corrupt-original", true, true),
    ] {
        let directory = fixture.path().join(case);
        let source = directory.join("source");
        fs::create_dir_all(&source).expect("source");
        fs::write(source.join("text.json"), r#"["one","two","three","four"]"#).expect("text");
        let entry = directory.join("adapter.py");
        let hint = if accepts_unchanged {
            ",'acceptsUnchangedBuild':True"
        } else {
            ""
        };
        let script = ADAPTER
            .replace(
                "'requiredFiles':['text.json']",
                &format!(
                    "'requiredFiles':['text.json'],'buildHints':{{'patchLocationsVersion':1{hint}}}"
                ),
            )
            .replace(
                " changed=[",
                &format!(
                    r#" stage=target.name
 source={{str(i):v for i,v in enumerate(data)}}
 assert 'translationsFile' in r or 'translations' in r
 if stage=='original':
  assert translations==({{}} if {accepts} else source), translations
 elif stage=='partial':
  assert translations.keys()=={{'0','2'}}, translations
  assert all(v!=source[k] for k,v in translations.items()), translations
 else:
  assert stage=='changed' and translations.keys()==source.keys(), translations
  assert all(v!=source[k] for k,v in translations.items()), translations
 assert ('patchLocationsFile' in r)==(stage=='partial')
 changed=["#,
                    accepts = if accepts_unchanged { "True" } else { "False" },
                ),
            );
        let script = if corrupt_original {
            script.replace(
                " out['build']=",
                " if stage=='original':\n  with (target/'text.json').open('ab') as file: file.write(b'\\n')\n out['build']=",
            )
        } else {
            script
        };
        fs::write(&entry, script).expect("adapter");
        let adapter = AdapterHandle::Python {
            entry,
            package_directory: None,
            id: "engine.fixture".into(),
            version: "1".into(),
        };
        let token = CancellationToken::new();
        let mut request = AdapterRequest::new("probe", &source);
        request.resource_files = Some(vec!["text.json".into()]);
        let probe = service
            .execute(&adapter, &request, &token)
            .await
            .expect("probe")
            .probe
            .expect("probe result");
        let hashes = std::collections::BTreeMap::from([(
            "text.json".to_owned(),
            hash_file(&source.join("text.json")).unwrap(),
        )]);
        let extracted = service
            .extract_with_original_roundtrip(&adapter, &source, &probe, &hashes, &token)
            .await;
        if corrupt_original {
            assert!(
                matches!(
                    extracted,
                    Err(gamel10n_engines::EngineError::Incompatible {
                        stage: "original-roundtrip",
                        ..
                    })
                ),
                "{case}: {extracted:?}"
            );
        } else {
            assert_eq!(extracted.unwrap().units.len(), 4, "{case}");
        }
        let result = service
            .verify_probed(
                &adapter,
                &source,
                &probe,
                &directory.join("verification"),
                &[],
                &token,
                None,
            )
            .await
            .expect("verification");
        assert_eq!(result.passed, !corrupt_original, "{case}: {result:?}");
        assert_eq!(result.original_roundtrip_passed, !corrupt_original);
        if corrupt_original {
            assert!(
                result
                    .diagnostics
                    .iter()
                    .any(|message| message.contains("原文回填改变了资源字节")),
                "{case}: {result:?}"
            );
        }
    }
}

#[tokio::test]
async fn overlay_verification_checks_effective_text_and_binds_read_only_patch_bytes() {
    let fixture = tempfile::tempdir().expect("fixture");
    let service = service(fixture.path().join("shared"));
    if !service.tools.python().is_file() {
        return;
    }
    for (case, expected_error) in [
        ("valid", None),
        ("nonempty-original", None),
        ("ignore-overlay", Some("未保留文本")),
        ("drop-untouched", Some("改变了文本数量")),
        ("mutate-patch", Some("修改了补丁输出")),
    ] {
        let directory = fixture.path().join(case);
        let source = directory.join("source");
        fs::create_dir_all(&source).expect("source");
        fs::write(source.join("text.json"), r#"["one","two","three","four"]"#).expect("text");
        // Unselected volumes affect naming, but their contents are never staged or hashed.
        fs::write(source.join("text.json.000"), b"unrelated media").expect("media");
        let original_hash = hash_file(&source.join("text.json")).expect("hash");
        let entry = directory.join("adapter.py");
        fs::write(
            &entry,
            include_str!("fixtures/overlay_adapter.py")
                .replace("CASE = 'valid'", &format!("CASE = '{case}'")),
        )
        .expect("adapter");
        let adapter = AdapterHandle::Python {
            entry,
            package_directory: None,
            id: "engine.fixture".into(),
            version: "1".into(),
        };
        let token = CancellationToken::new();
        let mut request = AdapterRequest::new("probe", &source);
        request.resource_files = Some(vec!["text.json".into(), "text.json.000".into()]);
        let probe = service
            .execute(&adapter, &request, &token)
            .await
            .expect("probe")
            .probe
            .expect("probe result");
        assert_eq!(probe.build_hints["patchPath"], "text.json.001");
        let verification = directory.join("verification");
        let result = service
            .verify_probed(&adapter, &source, &probe, &verification, &[], &token, None)
            .await
            .expect("verification");
        assert_eq!(
            result.passed,
            expected_error.is_none(),
            "{case}: {:?}",
            result.diagnostics
        );
        assert!(
            result.original_roundtrip_passed,
            "{case}: {:?}",
            result.diagnostics
        );
        if let Some(error) = expected_error {
            assert!(
                result
                    .diagnostics
                    .iter()
                    .any(|message| message.contains(error)),
                "{case}: {:?}",
                result.diagnostics
            );
        } else {
            assert!(verification.join("partial/text.json.001").is_file());
            assert!(!verification.join("partial/text.json").exists());
            assert!(!verification.join("sources/text.json.000").exists());
            assert_eq!(
                verification
                    .join("original")
                    .read_dir()
                    .expect("original output")
                    .count(),
                usize::from(case == "nonempty-original")
            );
        }
        assert_eq!(
            hash_file(&source.join("text.json")).expect("hash"),
            original_hash
        );
        assert!(!result.runtime_tested);
    }
}

#[tokio::test]
async fn sfa16_original_roundtrip_preserves_all_required_resources() {
    let fixture = tempfile::tempdir().expect("fixture");
    let service = service(fixture.path().join("shared"));
    assert!(
        service.tools.python().is_file(),
        "portable Python is required"
    );
    let source = fixture.path().join("source");
    fs::create_dir(&source).expect("fixture");
    // One AOS member containing a Huffman-compressed dialogue line, "A[B]".
    let member = [4, 0, 0, 0, 200, 36, 41, 108, 186, 78];
    let base = 0x111 + 40;
    let mut archive = vec![0u8; base];
    archive[4..8].copy_from_slice(&(base as u32).to_le_bytes());
    archive[8..12].copy_from_slice(&40u32.to_le_bytes());
    archive[0x111..0x11b].copy_from_slice(b"sample.scr");
    archive[base - 4..base].copy_from_slice(&(member.len() as u32).to_le_bytes());
    archive.extend_from_slice(&member);
    fs::write(source.join("scr.aos"), &archive).expect("fixture");

    // Structural PE fixture for the host's static image check. Its section is zero-filled.
    let mut executable = vec![0u8; 1024];
    executable[..2].copy_from_slice(b"MZ");
    executable[60..64].copy_from_slice(&64u32.to_le_bytes());
    executable[64..68].copy_from_slice(b"PE\0\0");
    executable[68..70].copy_from_slice(&0x14cu16.to_le_bytes());
    executable[70..72].copy_from_slice(&1u16.to_le_bytes());
    executable[84..86].copy_from_slice(&224u16.to_le_bytes());
    executable[86..88].copy_from_slice(&0x102u16.to_le_bytes());
    let optional = 88;
    executable[optional..optional + 2].copy_from_slice(&0x10bu16.to_le_bytes());
    executable[optional + 16..optional + 20].copy_from_slice(&0x1000u32.to_le_bytes());
    executable[optional + 28..optional + 32].copy_from_slice(&0x400000u32.to_le_bytes());
    executable[optional + 32..optional + 36].copy_from_slice(&0x1000u32.to_le_bytes());
    executable[optional + 36..optional + 40].copy_from_slice(&512u32.to_le_bytes());
    executable[optional + 56..optional + 60].copy_from_slice(&0x2000u32.to_le_bytes());
    executable[optional + 60..optional + 64].copy_from_slice(&512u32.to_le_bytes());
    executable[optional + 92..optional + 96].copy_from_slice(&16u32.to_le_bytes());
    let section = optional + 224;
    executable[section..section + 5].copy_from_slice(b".text");
    executable[section + 8..section + 12].copy_from_slice(&512u32.to_le_bytes());
    executable[section + 12..section + 16].copy_from_slice(&0x1000u32.to_le_bytes());
    executable[section + 16..section + 20].copy_from_slice(&512u32.to_le_bytes());
    executable[section + 20..section + 24].copy_from_slice(&512u32.to_le_bytes());
    executable[section + 36..section + 40].copy_from_slice(&0x60000020u32.to_le_bytes());
    fs::write(source.join("sfa16.exe"), &executable).expect("executable fixture");
    fs::write(source.join("sfa16.exe.le.config"), b"locale configuration fixture")
        .expect("locale profile fixture");

    // Supply the probe contract directly because discovery pins the real game's executable hash.
    let probe: gamel10n_engines::protocol::ProbeResult = serde_json::from_value(serde_json::json!({
        "engineId": "sfa16",
        "adapterId": "engine.sfa16.aos-v2",
        "adapterVersion": "2.0.4",
        "description": "LiLiM SFA16 / AOS v2 / SCR",
        "requiredFiles": ["scr.aos", "sfa16.exe", "sfa16.exe.le.config"],
        "originalExecutable": "sfa16.exe",
    }))
    .expect("probe contract");
    let hashes = probe
        .required_files
        .iter()
        .map(|name| {
            (
                name.clone(),
                hash_file(&source.join(name)).expect("source hash"),
            )
        })
        .collect();
    let adapter = AdapterHandle::BuiltinSfa16;
    let token = CancellationToken::new();
    let extraction = service
        .extract_with_original_roundtrip(&adapter, &source, &probe, &hashes, &token)
        .await
        .expect("SFA16 original roundtrip");
    assert_eq!(extraction.units.len(), 1);
    assert_eq!(extraction.units[0].source_text, "A[B]");

    let output = fixture.path().join("output");
    let mut request = AdapterRequest::new("build", &source);
    request.resource_files = Some(probe.required_files.clone());
    request.set_probe_context(&probe);
    request.output_directory = Some(output.clone());
    request.translations = Some(std::sync::Arc::new(
        extraction
            .units
            .iter()
            .map(|unit| (unit.id.clone(), unit.source_text.clone()))
            .collect(),
    ));
    let response = service
        .execute(&adapter, &request, &token)
        .await
        .expect("source roundtrip must pass the host contract");
    let build = response.build.expect("build result");
    assert_eq!(build.files, probe.required_files);
    assert_eq!(build.mode, gamel10n_engines::protocol::BuildMode::Replace);
    assert!(build.launch_target().unwrap().is_none());
    assert!(!output.join("sfa16.zh.exe").exists());
    for (name, expected_hash) in hashes {
        assert_eq!(
            hash_file(&output.join(&name)).expect("output hash"),
            expected_hash
        );
        assert_eq!(
            hash_file(&source.join(&name)).expect("source hash"),
            expected_hash
        );
    }
}

#[tokio::test]
async fn large_adapter_failures_keep_full_issues_and_bounded_diagnostics() {
    let fixture = tempfile::tempdir().expect("fixture");
    let service = service(fixture.path().join("shared"));
    assert!(
        service.tools.python().is_file(),
        "portable Python is required"
    );
    let game = fixture.path().join("game");
    fs::create_dir_all(&game).unwrap();
    fs::write(game.join("text.json"), r#"["one","two","three","four"]"#).unwrap();
    let script = ADAPTER.replace(
        "elif op=='validate':out['validation']={'passed':True,'issues':[],'runtimeStatus':'not-tested'}",
        r#"elif op=='validate':
 issues=[{'code':'missing-unit','message':'回填后缺少文本单元 unit-%d'%i,'unitId':'unit-%d'%i} for i in range(32504)]
 out['validation']={'passed':False,'issues':issues,'runtimeStatus':'not-tested'}"#,
    );
    let entry = fixture.path().join("adapter.py");
    fs::write(&entry, script).unwrap();
    let adapter = AdapterHandle::Python {
        entry,
        package_directory: None,
        id: "fixture".into(),
        version: "1".into(),
    };
    let directory = fixture.path().join("verification");
    let result = service
        .verify(
            &adapter,
            &game,
            &["text.json".into()],
            &directory,
            &[],
            &CancellationToken::new(),
            None,
        )
        .await
        .expect("verification report");
    assert!(!result.passed);
    assert!(result.original_roundtrip_passed);
    let diagnostics = result.diagnostics.join("\n");
    assert!(diagnostics.contains("32504"), "{diagnostics}");
    assert!(diagnostics.contains("unit-2"), "{diagnostics}");
    assert!(!diagnostics.contains("unit-3"), "{diagnostics}");
    assert!(diagnostics.chars().count() < 1000);
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(directory.join("verification.json")).unwrap()).unwrap();
    assert_eq!(report["adapterIssues"].as_array().unwrap().len(), 32504);
    assert_eq!(report["adapterIssues"][32503]["unitId"], "unit-32503");
}

#[tokio::test]
async fn validation_context_reuses_real_extractions_and_still_rejects_output_mutation() {
    let fixture = tempfile::tempdir().expect("fixture");
    let service = service(fixture.path().join("shared"));
    if !service.tools.python().is_file() {
        return;
    }
    let script = ADAPTER
        .replace("'requiredFiles':['text.json']", "'requiredFiles':['text.json'],'buildHints':{'patchLocationsVersion':1}")
        .replace("if op=='probe':", r#"if op in ('build','validate'):
 selected=json.loads(Path(r['translationsFile']).read_text(encoding='utf8'))
 if 0 < len(selected) < len(data):
  rows=json.loads(Path(r['patchLocationsFile']).read_text(encoding='utf8'))
  assert {u['id'] for u in rows} == selected.keys() and len(rows) == len(selected)
  assert all(u['resourcePath']=='text.json' and u['sourceText']==data[int(u['locator'])] for u in rows)
 else:
  assert 'patchLocationsFile' not in r
if op=='probe':"#)
        .replace(
            "out['extraction']=",
            "out['validationContextVersion']=1\n out['extraction']=",
        )
        .replace(
            "out['build']={'files':['text.json'],'warnings':[]}",
            "out['build']={'files':['text.json'],'warnings':[]}\n if changed!=data:\n  (target/'encoding.map').write_text('generated companion',encoding='utf8')\n  out['build']['files'].append('encoding.map')",
        )
        .replace(
            "elif op=='validate':out['validation']={'passed':True,'issues':[],'runtimeStatus':'not-tested'}",
            r#"elif op=='validate':
 context_path=Path(r['validationContextFile'])
 assert context_path.is_absolute()
 context=json.loads(context_path.read_text(encoding='utf8'))
 target=Path(r['outputDirectory'])
 assert context['schemaVersion']==1
 assert Path(context['sourceDirectory']).resolve()==root.resolve()
 assert Path(context['outputDirectory']).resolve()==target.resolve()
 assert context['resourceFiles']==r['resourceFiles']==['text.json']
 assert set(context['outputFiles'])=={'text.json','encoding.map'}
 assert r['buildMode']=='replace'
 assert r['outputFiles']==context['outputFiles']
 assert (target/'encoding.map').read_text(encoding='utf8')=='generated companion'
 translations=json.loads(Path(r['translationsFile']).read_text(encoding='utf8'))
 original=context['originalUnits'];modified=context['outputUnits']
 assert [u['id'] for u in original]==[str(i) for i in range(len(data))]
 assert [u['sourceText'] for u in original]==data
 assert [u['sourceText'] for u in modified]==json.loads((target/'text.json').read_text(encoding='utf8'))
 after={u['id']:u for u in modified}
 for unit in original:
  actual=after[unit['id']]
  assert actual['sourceText']==translations.get(unit['id'],unit['sourceText'])
  assert all(actual[key]==unit[key] for key in ('resourcePath','locator','context','kind'))
 unchanged=sum(unit['id'] not in translations for unit in original)
 assert unchanged == (2 if 'patchLocationsFile' in r else 0)
 if CORRUPT_OUTPUT:
  (target/'text.json').write_text('[]',encoding='utf8')
 out['validation']={'passed':True,'issues':[],'runtimeStatus':'not-tested'}"#,
        );
    // Even an exact file readback must supply the full translated list to
    // validators that requested it.
    let file_script = script.replace(
        "print(json.dumps(out,ensure_ascii=False))",
        "Path(r['responseFile']).write_text(json.dumps(out,ensure_ascii=False),encoding='utf8')",
    );
    for (name, script, corrupt_output) in [
        ("readonly-validator", &script, false),
        ("mutating-validator", &script, true),
        ("file-validator", &file_script, false),
    ] {
        let case = fixture.path().join(name);
        let game = case.join("game");
        fs::create_dir_all(&game).expect("fixture");
        fs::write(game.join("text.json"), r#"["one","two","three","four"]"#).expect("fixture");
        let source_hash = hash_file(&game.join("text.json")).expect("hash");
        let workspace = case.join("adaptation/current");
        fs::create_dir_all(&workspace).expect("workspace");
        let entry = workspace.join("adapter.py");
        fs::write(
            &entry,
            script.replace(
                "CORRUPT_OUTPUT",
                if corrupt_output { "True" } else { "False" },
            ),
        )
        .expect("adapter");
        let adapter = AdapterHandle::Python {
            entry,
            package_directory: None,
            id: "fixture".into(),
            version: "1".into(),
        };
        let probe = service
            .execute(
                &adapter,
                &AdapterRequest::new("probe", &game),
                &CancellationToken::new(),
            )
            .await
            .unwrap()
            .probe
            .unwrap();
        let result = service
            .verify_probed(
                &adapter,
                &game,
                &probe,
                &case.join("verify"),
                &[],
                &CancellationToken::new(),
                None,
            )
            .await
            .expect("verification");
        assert_eq!(result.passed, !corrupt_output, "{:?}", result.diagnostics);
        assert!(
            !fs::read_dir(case.join("verify")).unwrap().any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("validation-context-")
            }),
            "context directory must expire on success and failure"
        );
        if corrupt_output {
            assert!(
                result
                    .diagnostics
                    .iter()
                    .any(|message| message.contains("修改了补丁输出")),
                "{:?}",
                result.diagnostics
            );
        }
        assert_eq!(
            hash_file(&game.join("text.json")).expect("hash"),
            source_hash
        );
    }
}

#[tokio::test]
async fn partial_translation_must_preserve_untouched_units() {
    let fixture = tempfile::tempdir().expect("fixture");
    let service = service(fixture.path().join("shared"));
    if !service.tools.python().is_file() {
        return;
    }
    let game = fixture.path().join("game");
    fs::create_dir(&game).expect("fixture");
    fs::write(
        game.join("text.json"),
        "[\"one\",\"two\",\"three\",\"four\"]",
    )
    .expect("fixture");
    let entry = fixture.path().join("adapter.py");
    fs::write(
        &entry,
        ADAPTER.replace(".get(str(i),v)", ".get(str(i),'CORRUPTED')"),
    )
    .expect("fixture");
    let adapter = AdapterHandle::Python {
        entry,
        package_directory: None,
        id: "fixture".into(),
        version: "1".into(),
    };
    let result = service
        .verify(
            &adapter,
            &game,
            &["text.json".into()],
            &fixture.path().join("verify"),
            &[],
            &CancellationToken::new(),
            None,
        )
        .await
        .expect("verification");
    assert!(!result.passed);
    assert!(
        result
            .diagnostics
            .iter()
            .any(|item| item.contains("部分试译"))
    );
}

#[tokio::test]
async fn partial_translation_reports_speaker_drift_without_a_text_mismatch() {
    let fixture = tempfile::tempdir().expect("fixture");
    let service = service(fixture.path().join("shared"));
    if !service.tools.python().is_file() {
        return;
    }
    let game = fixture.path().join("game");
    fs::create_dir(&game).expect("fixture");
    fs::write(
        game.join("text.json"),
        r#"["name","dialogue","third","untouched"]"#,
    )
    .expect("fixture");
    let entry = fixture.path().join("adapter.py");
    fs::write(
        &entry,
        ADAPTER.replace(
            "'kind':'dialogue'",
            "'kind':'dialogue','speaker':data[0] if i==1 else None",
        ),
    )
    .expect("adapter");
    let adapter = AdapterHandle::Python {
        entry,
        package_directory: None,
        id: "fixture".into(),
        version: "1".into(),
    };
    let result = service
        .verify(
            &adapter,
            &game,
            &["text.json".into()],
            &fixture.path().join("verify"),
            &[],
            &CancellationToken::new(),
            None,
        )
        .await
        .expect("verification");
    assert!(!result.passed);
    assert!(result.original_roundtrip_passed);
    let issue = &result.issues[0];
    assert_eq!(issue.stage, "partial-translation-re-extraction");
    assert_eq!(
        issue.code,
        gamel10n_engines::VerificationIssueCode::IdentityMismatch
    );
    assert_eq!(issue.field_differences.len(), 1);
    assert_eq!(issue.field_differences[0].field, "speaker");
    assert_eq!(issue.expected, "\"name\"");
    assert_ne!(issue.expected, issue.actual);
    assert!(
        result
            .diagnostics
            .iter()
            .any(|message| message.contains("speaker"))
    );
}
