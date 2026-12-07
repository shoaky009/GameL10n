Python CLI protocol v1, with entry src/adapter.py and no dependency on the translator assembly.
Required request keys: protocolVersion, operation, sourceDirectory. Required response keys: protocolVersion, success.
A non-null probe MUST contain engineId, adapterId, adapterVersion, description and requiredFiles. Do not omit identity
fields or synthesize successful evidence: every CLI operation and test_adapter must actually run against current resources.
All generated analysis and adapter logic uses Python. No C# compilation, csproj, NuGet restore or build tasks.
test_adapter reuses the persisted release selection; optional releaseFiles replaces it. update_release_files changes
only selected entries. New src/*.py and copied built-ins auto-register; other dependencies declare source/runtime/asset/license
roles and short purposes once through write_file/download_tool or update_release_files. tools/* maps to workspace src/tools/*. Include required indirect dependencies/notices, not probes,
samples, reports or unused tools. Only this selected package is syntax-checked, tested and published (manifest v4).
Selected tools are packaged as tools/ beside src/. Locate them relative to request.adapterDirectory;
use subprocess argument arrays, and keep any attribution/source metadata in tools/sources.json.
Read one UTF-8 JSON request from stdin. Write diagnostics to stderr. All JSON properties use camelCase.
User-facing warnings, errors and issue messages must be concise, actionable Chinese; keep detailed research in development notes.
Request: {protocolVersion:1,operation:"probe"|"extract"|"build"|"validate",sourceDirectory,outputDirectory,
  resourceFiles:[relativePath],buildHints,buildMode,outputFiles:[relativePath],probeFiles:[{path,length,headerBytes}],probeRanges:[{path,offset,length,dataPath}],
  probeReadLimits,responseFile,translationsFile,translations,validationContextFile,toolPaths,adapterDirectory}.
tools/engine-reference.json declares the shared library and interpreter dependency and records the tested library version; test_adapter prepares it automatically. Adapters execute with the currently installed shared library.
use_engine_reference also supplies tools/gamel10n_host.py. For direct NativeAOT calls pass nativeTools=true.
Built-in templates and copied components declare their own dependencies. Declaring the native runtime supplies
vnTextPatch, vnTextPatchCommand and hostCommand in toolPaths.
Python can call existing python.engines/python.archives modules without rewriting their algorithms.
from tools.gamel10n_host import parser, component accesses the installed parsers and precompiled font/encoding components.
Implement bounded probe in Python; full-file parsers must never run against truncated probe input.
Native tool hashes record the build used for verification. Published adapters use the installed native runtime. The host supplies registered public assets on demand.
Never hardcode these paths, download libraries from adapter code, or copy shared runtimes into game output.
Always enumerate the current resourceFiles or sourceDirectory; filenames from the development game must not be pinned.
Resource discovery patterns accept *, ? and ** with / separators (e.g. **/*.dat), and form a union, not required-file conditions.
Optional test_adapter recognition is a separate schemaVersion:1 declaration of required and hints file rules.
Each rule selects ANY of patterns; size constraints and ALL signatures hold on one file. All required rules must match;
hints only rank candidates. Signatures use hex bytes and offset>=0: origin start (default) counts to signature start;
origin end counts backwards from EOF to signature end. Unknown evidence retains a candidate for CLI probe.
Publish the necessary format checks already used by probe in recognition.required, especially when resourcePatterns includes executables, sidecars or wildcards. Use format markers shared across games. Keep optional companions in hints. Omit recognition to keep saved conditions.
The host owns indexing, ranking and I/O budgets; declaration changes version the package without changing CLI v1.
During probe, sourceDirectory contains only up to 65536 header bytes per candidate. probeFiles reports original lengths
and actual headerBytes. To inspect a footer, index or PE resource outside that header, return
{protocolVersion:1,success:true,probeReads:[{path,offset,length}]} without a probe result. The host invokes probe again
locally with cumulative probeRanges; read each dataPath from offset 0 for the specified original-file range.
Only current candidate paths are allowed, offsets are absolute and nonnegative. Limits: 4 additional rounds,
64 ranges total, 1 MiB per range and 8 MiB total. Batch independent ranges; never request an identical range twice.
Prefer footer -> index/PE resource -> selected script/font/EXE resources; do not stage full media just to read an index.
Ranges are temporary read-only input, not requiredFiles. Return the final probe (or probe:null) once selection is known.
Do not infer unsupported formats from missing bytes or classify archive contents by filename/size alone.
Full extract/build/validate operations receive host source snapshots. Read sources only; do not modify them.
For build, load the unit-ID-to-text dictionary from translationsFile when non-null, else from inline translations.
Write the full response JSON to the absolute responseFile path when supplied (open with encoding='utf-8' and json.dump
supports large extractions). An inline stdout JSON response is also supported for legacy adapters.
Each CLI operation is cancellable. Probe has a 45-second total budget; other operations have a ten-minute timeout. stdout/stderr diagnostics are limited to 8 MiB for new
packages; extraction responses written to responseFile have no fixed byte limit. Do not print extraction data to stdout.
Response: {protocolVersion:1,success:true,error:null,probe|extraction|build|validation:...}; failures use success:false,error.
Preserve the concrete build/validate failure from the writer or component. For a failed individual translation, include
its public ID as unitId=<JSON string> in error (e.g. unitId="script:record:42"), or set validation.issues[].unitId.
For a rejected glyph or unencodable character, report its Unicode code point (U+XXXX). For a whole-resource failure,
identify the resource and reason. Only attach a unit ID that the failing operation actually identified.
Resource operations may return errorKind:"incompatible" when the current implementation cannot handle the resources.
During regular recognition, failed extraction, original rebuild or readback allows other candidates and then intelligent
adaptation; legacy failures without errorKind use this fallback too. Report I/O or missing dependencies explicitly as
errorKind:"io" or "dependency" to stop instead. Do not classify cancellation or infrastructure failures as incompatibility.
Probe: {engineId,adapterId,adapterVersion,description,requiredFiles:[relativePath],warnings:[],originalExecutable:null,buildHints:{}}.
Optional probe.launch:{executable,arguments:"",workingDirectory:"."} declares the original game entry from established
resource or launch-configuration evidence. Paths are relative to the game root with / separators. Omit when ambiguous;
do not choose the first/largest EXE or research extra facts solely to fill this field. This does not add the EXE to requiredFiles.
Optional buildHints stores small per-game build choices derived from candidate names, e.g. an unused overlay volume path.
Set buildHints.usesTargetLanguage=true for locale-sensitive output. Build and validate then receive targetLanguage from the selected translations, or zh-Hans for synthetic Chinese verification.
Set buildHints.fixedOutputEncoding="cp932" only when every translated field of the selected game is written using strict CP932 and requires the incoming Unicode text to be directly representable by that codec. The host can then identify unsupported characters before build. Omit the hint for Unicode, tunnel mappings, character escapes, or per-resource codecs. Preserve Unicode translations and implement the runtime and resource encoding needed for the target language.
The host persists and forwards buildHints to extract/build/validate, including verification. Compute the hints in bounded probe from the candidate
filenames; do not stage/hash unrelated media to choose an output name. Real-game hints take precedence over the staged subset's hints.
Reuse the saved name on subsequent builds, even after that patch is installed; do not hardcode game names or increment on every build.
requiredFiles must be a nonempty subset of candidates and include every file needed by full operations. If EXE changes
are needed, declare originalExecutable and include it in requiredFiles so its original bytes are preserved as source.
Discover and include any launch configuration needed by full operations, such as the original EXE's .le.config.
Extraction: {units:[{id,resourcePath,locator,sourceText,context,speaker:null,kind:"dialogue"}],warnings:[]}.
Optional unit.protectedTokens:[string] declares exact engine-specific substitution tokens present in sourceText
(at most 64 nonempty tokens, each <=256 characters). The host masks all occurrences for translation and checks their counts.
Only declare runtime syntax; visible prose must remain translatable. Preserve declarations during build/re-extraction.
Optional unit.sharedTextGroup is a stable, resource-local string identifying multiple extraction units that refer to one physical text field. Declare it only when the storage semantics establish a shared field, such as a repeated reference to the same group name; identical original strings alone are insufficient. All members must have identical sourceText and protectedTokens. Preserve every member's existing id and sharedTextGroup through extraction and readback. The host supplies the same synthetic translation to these members and expands partial translation selections to the complete group. Reject conflicting explicit translations for one group; do not silently choose a value.
IDs must be unique and stable across changed text lengths; retain resourcePath, locator, kind and speaker.
Empty or whitespace-only display slots and spacing literals stay unchanged in the script; omit them from translation units.
Keep position-based IDs stable when omitting them. The host also excludes returned whitespace-only units after validating
every original record, including duplicate IDs and resource paths. Repeated visible text at different positions is valid.
Extract player-visible dialogue/narration, names, choices, UI/menu labels, item/equipment names and descriptions,
skills/traits, tutorials and system messages when their storage and usage are established. Never extract internal IDs,
bytecode, resource paths, conditions, developer diagnostics or image/video lettering. No hard count/size limit on units.
Suggested kinds: dialogue, name, choice, ui, item, skill, system. Existing units retain their IDs, context and kind when coverage expands.
For Unity, check relevant TextAssets, serialized MonoBehaviour/ScriptableObject fields, scene/UI components and runtime literals;
Dialogue_* is only one possible source. Internal object names and IL2CPP metadata strings are not automatically display text.
With stripped type trees, establish field layout and consumers before rewriting. Add scenes/metadata to discovery and requiredFiles
only when the implemented path needs them. Report observed unhandled categories in warnings; resource tests do not prove full coverage.
Build: {files:[relativePath],mode:"replace"|"overlay",warnings:[],launchExecutable:null}. Missing mode means replace.
Optional build.launch:{location:"game"|"patch",executable,arguments:"",workingDirectory:"."} declares one complete launch
configuration. game refers to an existing game entry (including a macOS .app). patch requires the executable file in files.
Windows entries use EXEs. Linux and macOS entries use executable host binaries or scripts with a shebang and execute permission.
For a patch-supplied .app, declare its actual Contents/MacOS executable file. workingDirectory is relative to the installed game root.
Windows passes arguments as a raw command-line tail. Linux and macOS split shell-style quoted words into argv without shell expansion.
launchExecutable selects a patch-output executable with empty arguments and the game root as working directory.
If both fields are returned they must select the same patch entry. Omit launch metadata to inherit the project's original entry.
Write files only inside outputDirectory and declare all outputs.
In replace mode, original-text build must reproduce every source resource byte for byte under its original path;
translated builds must also preserve every source resource path.
Original-text verification supplies source strings as translations. Compare the supplied text with the source before re-encoding or repacking a member.
Set buildHints.acceptsUnchangedBuild=true if an empty translation map yields the same build result and companion files
as supplying every source string. The host can then pass an empty map in the original-text verification build and check the output as usual.
Declare generated companions (e.g. encoding maps) in build.files even when absent from original inputs.
Validation receives buildMode and outputFiles from build.mode/files in both replace and overlay modes.
For archive writers that already verify decoded edits, the optional member-readback component carries build.memberReadback
to the paired validate request. Read the final effective members, check their digests and preserve archive/companion checks.
Missing or stale records select ordinary validation. Publication still independently re-extracts translated output.
For costly repeated parsing with verifiable edit scope, probe.buildHints.patchLocationsVersion:1 opts partial builds and
validation into patchLocationsFile (original units for the selected IDs). See the optional patch-locations component.
Replace-mode verification re-extraction receives validated build.files as resourceFiles, with sourceDirectory set to the build output.
Read companions from that directory and preserve original text resource paths/IDs. Original-input companions still belong in requiredFiles.
Overlay mode is opt-in for Python adapters with established runtime mounting/override rules. Output only NEW paths with changed
members and necessary companions, never copies of unchanged originals. It cannot replace a path present in sourceDirectory;
use replace when EXE/config/original-file replacement is needed. A no-change original build should return mode:overlay,files:[].
Overlay re-extraction receives original sourceDirectory/resourceFiles, patch outputDirectory, buildMode:"overlay" and outputFiles
from build.files. Read the effective ORIGINAL + PATCH namespace using the proven engine precedence, not just the patch's members.
Preserve original public IDs, resourcePath, locator, context, kind, speaker and protectedTokens; never switch identity to the new volume.
Validation receives the same buildMode/outputFiles. Independently check member paths, winning payloads and untouched data; do not
trust the mode or a passed flag. Source and patch are read-only during extract/validate. No physical merged-directory copy is needed.
The existing original/partial/full verification stages compare effective texts, unchanged units and source hashes. A nonempty
original overlay must read back unchanged text and pass validation; an empty original overlay must leave source bytes untouched.
Overlay correctness does not establish game load order or rendering at runtime. Without sufficient engine evidence use replace;
use existing evidence and reusable writers/loading components, without extra research calls, hook development, candidate trials or
verification stages solely for smaller output. Retain this choice on continuation unless new evidence or the task requires changing it.
Keep the original executable name and launch entry by default. EXE changes need an identified runtime requirement;
output necessary changes under the original relative path in replace mode. The host handles installation backups;
do not modify sources, create adapter-managed backups or emit a renamed game EXE merely to preserve the original.
Only when launch-time setup requires a launcher, output a standalone executable for the game platform, explain the need, include it in files
and declare that relative path through launch or launchExecutable.
New EXE/CMD/BAT/PowerShell outputs and executable Unix programs or scripts require an explicit entry through launch or launchExecutable.
Per-EXE .le.config files must be discovered and included alongside selected EXEs,
preserved byte for byte during translated builds. Host checks these conditions before publication.
Omitting both launch declarations retains the original entry; do not hide a required font or locale launcher.
Preserve the original locale launch route/profile and working directory. Existing *.exe.le.config is strong evidence of
a Locale Emulator dependency; directly starting the game EXE can bypass it. Script encoding, cmd chcp and managed culture
do not establish the native process ACP/locale needed for ANSI filenames, movie paths, window titles and UI.
Launcher font registrations must remain available until the actual game exits, including across intermediary launchers.
Every new or changed EXE gets independent host PE checks. Preserve ASLR and valid relocations; static checks do not prove runtime.
Validate success: {passed:true,issues:[],runtimeStatus:"not-tested"}.
Validate failure: {passed:false,issues:[{code,message,unitId:null}],runtimeStatus:"not-tested"}.
Every issue is a blocking validation error. passed:true with nonempty issues is invalid. Put nonblocking coverage,
font differences and untested-runtime notices in probe/extraction/build.warnings, never in validation.issues.
For expensive text comparisons, copy validation-units with the writer. Wrap the outer entry with
`run_with_validation_context(request, dispatch)` from tools.validation_units. In dispatch(request, context),
validate can use `actual = context["outputUnits"] if context is not None else extract_output(request)`.
Use originalUnits only when the check needs the original texts. Keep archive-member, untouched-field, encoding
and glyph checks on both paths. The wrapper declares top-level validationContextVersion:1 on successful extraction.
Custom wiring may declare the same capability when validate consumes tools.gamel10n_host.validation_context(request).
During verification the helper reads validationContextFile, bound to this source and output. It returns
{schemaVersion:1,sourceDirectory,outputDirectory,resourceFiles,outputFiles,originalUnits,outputUnits,translations}
with outer IDs and the current request's translations. It returns None when the file is absent and rejects mismatched
bindings. The temporary file expires after validate. Nested parser/component calls strip outer context and capabilities.
The host checks source integrity, original-byte roundtrip, distinct Unicode changes, stable identities, declared outputs
and PE structure before publication. A self-reported passed flag alone is insufficient; runtime remains not-tested.
Changed-text re-extraction can pass when encoder and decoder share an incorrect mapping. Verify translated bytes and
expected glyph bitmaps independently; before PUA remapping, check the shipped EXE's string traversal and glyph lookup ranges.
When translated script bytes require a substitute codepoint, a missing game-side glyph or decoder is a blocking
validation issue. Keep the verified archive and text implementation and repair the display path. Reserve runtime
checks for the appearance of a complete implementation. For supported QLIE ImoScripter fields the host reads
the rebuilt script independently and checks the selected system fonts, their glyph aliases and the font launch route.
Companion text indexes must match the output's actual string references or relocated command targets. Re-read those
records and check index offsets against them; finding expected text in an unreferenced appended area is not a valid rebuild.
Preserve the original font style by default. For GDI, verify the selected face and required glyphs; do not silently accept substitution.
Check the engine's own font lists, charset/pitch filters and full-name matching too. A font available to a direct GDI probe
may be rejected by the engine (e.g. QLIE system_fix with proportional fonts, or elfFullName's Regular suffix omitted in config).
Locale Emulator may replace enumerated full names from localized font name-table ID 4. Keep this metadata consistent
with configuration and native enumeration; host-only font probes cannot establish selection through the game's locale route.
Compare replacement font size, baseline and advances using the engine's actual height/width requests, including positive cell heights.
Independent glyph probes do not establish game startup, ANSI resource/movie path handling or in-game rendering.
Package identity is an engine or structural template {kind:"engine"|"template",key,name}, never a game title.
Recognition of this game does not establish compatibility for other games; those receive independent verification.

Minimal complete JSON examples (paths and template identities are illustrative; discover current files):

probe request:
```json
{"protocolVersion":1,"operation":"probe","sourceDirectory":"C:/host/source","resourceFiles":["scripts.dat"],"probeFiles":[{"path":"scripts.dat","length":131072,"headerBytes":65536}]}
```
probe response:
```json
{"protocolVersion":1,"success":true,"probe":{"engineId":"example-format","adapterId":"template.example-format","adapterVersion":"1","description":"已识别示例脚本格式。","requiredFiles":["scripts.dat"],"warnings":[],"originalExecutable":null}}
```
Unsupported data returns null; a supported probe must select real required resources:
```json
{"protocolVersion":1,"success":true,"probe":null}
```
Extra probe range response, without a simultaneous probe result:
```json
{"protocolVersion":1,"success":true,"probeReads":[{"path":"scripts.dat","offset":131056,"length":16}]}
```
The next probe request retains the same headers and supplies cumulative ranges:
```json
{"protocolVersion":1,"operation":"probe","sourceDirectory":"C:/host/source","resourceFiles":["scripts.dat"],"probeFiles":[{"path":"scripts.dat","length":131072,"headerBytes":65536}],"probeRanges":[{"path":"scripts.dat","offset":131056,"length":16,"dataPath":"C:/host/ranges/range-0.bin"}]}
```
extract request and response:
```json
{"protocolVersion":1,"operation":"extract","sourceDirectory":"C:/host/source","resourceFiles":["scripts.dat"]}
```
```json
{"protocolVersion":1,"success":true,"extraction":{"units":[{"id":"scripts.dat:record:0","resourcePath":"scripts.dat","locator":"record:0","sourceText":"原文","context":"旁白","speaker":null,"kind":"dialogue"}],"warnings":[]}}
```
build request and response (missing translation IDs retain original text):
```json
{"protocolVersion":1,"operation":"build","sourceDirectory":"C:/host/source","outputDirectory":"C:/host/output","resourceFiles":["scripts.dat"],"translations":{"scripts.dat:record:0":"译文"}}
```
```json
{"protocolVersion":1,"success":true,"build":{"files":["scripts.dat"],"warnings":[],"launchExecutable":null}}
```
Overlay build response and effective re-extraction request (only after confirming runtime override rules):
```json
{"protocolVersion":1,"success":true,"build":{"mode":"overlay","files":["scripts.patch.dat"],"warnings":[],"launchExecutable":null}}
```
```json
{"protocolVersion":1,"operation":"extract","sourceDirectory":"C:/host/source","resourceFiles":["scripts.dat"],"outputDirectory":"C:/host/output","buildMode":"overlay","outputFiles":["scripts.patch.dat"],"buildHints":{"patchPath":"scripts.patch.dat"}}
```
validate request and response (inspect the supplied output, without modifying it):
```json
{"protocolVersion":1,"operation":"validate","sourceDirectory":"C:/host/source","outputDirectory":"C:/host/output","resourceFiles":["scripts.dat"],"buildMode":"replace","outputFiles":["scripts.dat"],"translations":{"scripts.dat:record:0":"译文"}}
```
```json
{"protocolVersion":1,"success":true,"validation":{"passed":true,"issues":[],"runtimeStatus":"not-tested"}}
```
A failed resource validation is a successful CLI response with blocking issues:
```json
{"protocolVersion":1,"success":true,"validation":{"passed":false,"issues":[{"code":"text-mismatch","message":"回读文本不一致，请修复脚本写回。","unitId":"scripts.dat:record:0"}],"runtimeStatus":"not-tested"}}
```
A failed CLI operation reports its actual error:
```json
{"protocolVersion":1,"success":false,"error":"脚本索引超出文件范围，请检查格式版本。"}
```
