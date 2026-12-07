# Engine archive reference fixture

These source fixtures retain their provenance for format regression work. Rust tests are under each crate; the component integration checks described below are not automatically enabled by copying the fixtures.

`renpy-rpyc-reference-e9b8018.zip` contains the RPA/XP3 archive modules, `python/engines/renpy_rpyc.py`, `renpy_pickle.py`, the `python/common/{contract,binary,safety}.py` dependencies and package markers from commit `e9b801879f37cee98a9dfc8afbbcf5ffa929c04c`, together with its GPL-3.0 license and provenance notice. It is used only for offline integration tests. `renpy_rpyc_fixture.py` constructs synthetic two-slot ASTs without importing Ren’Py. The checks cover the fixed protocol, both-slot edits, nontext preservation, protected controls, and conflicts between loose or archived source/compiled scripts; no game assets are included.

The RPA and XP3 archive modules retain their original MIT copyright and license headers. [GalTransl-GalGameReverse-Skill](https://github.com/GalTransl/GalTransl-GalGameReverse-Skill/tree/e9b801879f37cee98a9dfc8afbbcf5ffa929c04c/python/archives)

`kirikiri-scn-reference-442ae2f.zip` contains the package markers and `kirikiri_psb.py` / `kirikiri_scn.py` from GalTransl-GalGameReverse-Skill commit `442ae2ff5a8a2bdad43e9e99a10b4c224593221a`, together with its GPL-3.0 and GARbro MIT license texts. `kirikiri_scn_fixture.py` builds synthetic PSB trees without game resources. `check_kirikiri_scn_component.py`, invoked by the Python component suite, checks local reference edits, derived speech/search strings and lengths, unchanged data, explicit language selection and isolated unsupported fields using the pinned reader/writer. SMIL integration tests reuse these trees inside synthetic encrypted XP3 archives.
