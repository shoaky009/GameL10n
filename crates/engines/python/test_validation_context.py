"""Shared parser diagnostics and verification-scoped extraction contexts."""
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch


ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location('validation_host', ROOT / 'adapters/components/shared/gamel10n_host.py')
HOST = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(HOST)
sys.path.insert(0, str(ROOT / 'adapters'))
from components.patch_locations import patch_locations, run_with_patch_locations
from components.validation_units import run_with_validation_context


class ParserDiagnosticTest(unittest.TestCase):
    def test_parser_reports_input_offset_and_underlying_failure(self):
        failure = dict(error="无法解析脚本。", diagnostic=dict(
            resourcePath="archive/scene", offset=0, inner=dict(
                errorType="System.InvalidOperationException", message="Stack empty.",
                stackTrace="   at System.Collections.Stack.Pop()\n   at VNTextPatch.Shared.Reader.Read() + 0x37")))
        result = subprocess.CompletedProcess([], 1, json.dumps(failure), "")
        with patch.object(HOST.subprocess, 'run', return_value=result), self.assertRaises(RuntimeError) as raised:
            HOST.parser(dict(toolPaths=dict(vnTextPatchCommand=['parser'])), 'Majiro')
        self.assertEqual(str(raised.exception), "无法解析脚本。 · archive/scene · 文件偏移 0x0 · "
                         "System.InvalidOperationException · Stack empty. · VNTextPatch.Shared.Reader.Read")

    def test_parser_accepts_failures_from_tools_without_diagnostics(self):
        self.assertEqual(HOST._parser_error(dict(error="无法解析脚本。"), ""), "无法解析脚本。")
        self.assertEqual(HOST._parser_error({}, "工具启动失败"), "工具启动失败")


class ValidationContextTest(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.context_path = self.root / 'context.json'
        self.request = dict(operation='validate', sourceDirectory=str(self.root / 'source'),
                            outputDirectory=str(self.root / 'output'), resourceFiles=['scripts.dat'],
                            translations={'stable-id': '内联译文'}, validationContextFile=str(self.context_path))
        self.unit = dict(id='stable-id', resourcePath='scripts.dat', locator='record:1',
                         sourceText='原文', context='保留上下文', kind='dialogue')
        self.context = dict(schemaVersion=1, sourceDirectory=self.request['sourceDirectory'],
                            outputDirectory=self.request['outputDirectory'], resourceFiles=['scripts.dat'],
                            outputFiles=['scripts.dat', 'encoding.map'], originalUnits=[self.unit],
                            outputUnits=[dict(self.unit, sourceText='文件译文')])
        self.write_context()

    def write_context(self):
        self.context_path.write_text(json.dumps(self.context, ensure_ascii=False), encoding='utf-8')

    def test_absent_context_keeps_legacy_validation_available(self):
        self.assertIsNone(HOST.validation_context({}))

    def test_outer_adapter_advertises_only_its_successful_extraction(self):
        for operation, response, expected in [
            ('extract', {'extraction': {'units': []}}, 1),
            ('extract', {'success': False, 'extraction': {'units': []}}, None),
            ('extract', {'extraction': None}, None),
            ('build', {'build': {'files': []}}, None),
        ]:
            with self.subTest(operation=operation, response=response):
                request = {'operation': operation, 'validationContextFile': 'unused'}
                adapter = Mock(return_value=dict(response, validationContextVersion=9))
                result = run_with_validation_context(request, adapter)
                adapter.assert_called_once_with(request, None)
                self.assertEqual(result.get('validationContextVersion'), expected)

    def test_adapter_reuses_units_and_checks_its_format_on_both_paths(self):
        text_file = Path(self.request['outputDirectory']) / 'scripts.dat'
        text_file.parent.mkdir()
        companion = text_file.with_suffix('.map')

        def validate(request, context):
            text = (context['outputUnits'][0]['sourceText'] if context is not None
                    else text_file.read_text(encoding='utf-8'))
            return {'validation': {'passed': text == '文件译文' and companion.read_bytes() == b'MAP'}}

        companion.write_bytes(b'MAP')
        self.assertTrue(run_with_validation_context(self.request, validate)['validation']['passed'])
        ordinary = self.request.copy()
        del ordinary['validationContextFile']
        for translated, expected in [('原文', False), ('文件译文', True)]:
            text_file.write_text(translated, encoding='utf-8')
            self.assertEqual(run_with_validation_context(ordinary, validate)['validation']['passed'], expected)
        companion.write_bytes(b'bad')
        for request in (self.request, ordinary):
            self.assertFalse(run_with_validation_context(request, validate)['validation']['passed'])
        self.context_path.write_text('{')
        with self.assertRaises(json.JSONDecodeError):
            run_with_validation_context(self.request, validate)

    def test_registered_writer_handles_partial_build_and_validation_with_companions(self):
        def dispatch(request, write_resources):
            if request['operation'] == 'probe':
                return {'probe': {'buildHints': {'volumes': ['scripts.dat']}}}
            write_resources('scripts.dat')
            return {'companion': 'font.dat'}

        partial, full = Mock(return_value=True), Mock()

        def run(request):
            return run_with_patch_locations(request, dispatch, partial=partial, full=full)

        self.assertEqual(run({'operation': 'probe'})['probe']['buildHints'],
                         {'volumes': ['scripts.dat'], 'patchLocationsVersion': 1})
        for op in ('build', 'validate'):
            request = {'operation': op, 'patchLocationsFile': 'selected.json'}
            self.assertEqual(run(request), {'companion': 'font.dat'})
            partial.assert_called_with(request, 'scripts.dat')
        full.assert_not_called()
        run({'operation': 'build'})
        full.assert_called_once_with({'operation': 'build'}, 'scripts.dat')
        partial.return_value = False
        run(request)
        full.assert_called_with(request, 'scripts.dat')
        partial.side_effect = ValueError('damaged output')
        with self.assertRaisesRegex(ValueError, 'damaged output'):
            run(request)
        self.assertEqual(full.call_count, 2)

    def test_patch_locations_require_all_selected_ids_in_current_resources(self):
        path = self.root / 'locations.json'
        request = dict(self.request, patchLocationsFile=str(path))
        translations = self.request['translations']
        for rows, expected in (([self.unit], {'scripts.dat': [self.unit]}), ([], None),
                               ([self.unit, self.unit], None),
                               ([dict(self.unit, resourcePath='other.dat')], None)):
            path.write_text(json.dumps(rows), encoding='utf-8')
            self.assertEqual(patch_locations(request, translations), expected)
        self.assertIsNone(patch_locations(self.request, translations))

    def test_context_preserves_units_and_loads_current_translations_file(self):
        translations = self.root / 'translations.json'
        translations.write_text(json.dumps({'stable-id': '文件译文'}), encoding='utf-8-sig')
        context = HOST.validation_context(dict(self.request, translationsFile=str(translations)))
        self.assertEqual(context['originalUnits'], [self.unit])
        self.assertEqual(context['outputFiles'], ['scripts.dat', 'encoding.map'])
        self.assertEqual(context['translations'], {'stable-id': '文件译文'})
        self.assertEqual(HOST.validation_context(self.request)['translations'], {'stable-id': '内联译文'})

    def test_context_rejects_other_operations_versions_and_resource_bindings(self):
        for changes in (dict(operation='build'), dict(sourceDirectory=str(self.root / 'other-source')),
                        dict(outputDirectory=str(self.root / 'other-output')), dict(resourceFiles=['other.dat'])):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                HOST.validation_context(dict(self.request, **changes))
        self.context['schemaVersion'] = 2
        self.write_context()
        with self.assertRaisesRegex(ValueError, '版本'):
            HOST.validation_context(self.request)

    def test_nested_tools_drop_outer_context_and_do_not_advertise_their_capability(self):
        request = dict(self.request, buildMode='overlay', outputFiles=['scripts.patch.dat'], patchLocationsFile='outer.json',
                       buildHints=dict(patchPath='scripts.patch.dat'),
                       toolPaths=dict(vnTextPatchCommand=['native-parser'], hostCommand=['native-host']))
        response = dict(protocolVersion=1, success=True, validationContextVersion=1)
        for invoke in (lambda: HOST.parser(request, 'Renpy', sourceDirectory='unpacked'),
                       lambda: HOST.invoke('component', request)):
            with self.subTest(invoke=invoke), patch.object(HOST.subprocess, 'run', return_value=
                    subprocess.CompletedProcess([], 0, json.dumps(response), '')) as run:
                result = invoke()
                payload = json.loads(run.call_args.kwargs['input'])
                for key in ('validationContextFile', 'patchLocationsFile', 'buildMode', 'outputFiles', 'buildHints'):
                    self.assertNotIn(key, payload)
                self.assertNotIn('validationContextVersion', result)

    def test_overlay_context_binds_the_actual_patch_files(self):
        request = dict(self.request, buildMode='overlay', outputFiles=self.context['outputFiles'])
        self.assertIsNotNone(HOST.validation_context(request))
        with self.assertRaisesRegex(ValueError, '覆盖包清单'):
            HOST.validation_context(dict(request, outputFiles=['other.patch.dat']))


if __name__ == '__main__':
    unittest.main()
