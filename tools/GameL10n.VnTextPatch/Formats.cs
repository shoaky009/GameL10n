using System.Text;
using System.Text.RegularExpressions;
using VNTextPatch.Shared;
using VNTextPatch.Shared.Scripts;
using VNTextPatch.Shared.Scripts.AdvHd;
using VNTextPatch.Shared.Scripts.ArcGameEngine;
using VNTextPatch.Shared.Scripts.Artemis;
using VNTextPatch.Shared.Scripts.Ethornell;
using VNTextPatch.Shared.Scripts.Kirikiri;
using VNTextPatch.Shared.Scripts.Majiro;
using VNTextPatch.Shared.Scripts.Mware;
using VNTextPatch.Shared.Scripts.Propeller;
using VNTextPatch.Shared.Scripts.RealLive;
using VNTextPatch.Shared.Scripts.ShSystem;
using VNTextPatch.Shared.Scripts.Silkys;
using VNTextPatch.Shared.Scripts.Softpal;
using VNTextPatch.Shared.Scripts.SystemNnn;
using VNTextPatch.Shared.Scripts.TmrHiroAdvSystem;
using VNTextPatch.Shared.Scripts.Yuris;

namespace GameL10n.VnTextPatch;

internal sealed record Format(string Key, Func<IScript> Create, string[] Extensions, string[] Companions,
    Func<string, bool>? ProbeFile = null, Func<Encoding, Encoding, IScript>? CreateWithEncoding = null)
{
    public bool Matches(string path) => Extensions.Contains(Path.GetExtension(path), StringComparer.OrdinalIgnoreCase);
    public static Format Get(string key) => All.FirstOrDefault(x => x.Key.Equals(key, StringComparison.OrdinalIgnoreCase))
        ?? throw new InvalidDataException("未找到该引擎的内置脚本解析器。");

    public static readonly Format[] All =
    [
        new("AdvHd", () => new AdvHdScript(), [".ws2"], [],
            CreateWithEncoding: (source, output) => new AdvHdScript(source, output)),
        new("ArtemisAsb", () => new ArtemisAsbScript(), [".asb"], []),
        new("ArtemisAst", () => new ArtemisAstScript(), [".ast"], []),
        new("ArtemisTxt", () => new ArtemisTxtScript(), [".art", ".txt"], [],
            path => MatchesTxtSyntax(path, @"(?m)^\s*\[(?:name|sel_text)(?:\s|\])")),
        new("Age", () => new AgeScript(), [".bin"], ["CHINIT.BIN"]),
        new("CatSystem", () => new CatSystemScript(), [".cst"], []),
        new("CSystem", () => new CSystemScript(), [".a0"], []),
        new("Ethornell", () => new EthornellScript(), [".bgi", ""], []),
        new("Kaguya", () => new KaguyaScript(), [".dat"], []),
        new("KirikiriKs", () => new KirikiriKsScript(), [".ks", ".txt"], [],
            path => MatchesTxtSyntax(path, @"(?m)(?:^\s*@(?:iscript|jump|s|p|l|r|cm|eval|font)\b|\[(?:iscript|jump|p|l|r|cm|eval|font)(?:\s|\]))")),
        new("KirikiriSoc", () => new KirikiriSocScript(), [".soc"], []),
        new("KirikiriTjs", () => new KirikiriTjsScript(), [".tjs"], []),
        new("Majiro", () => new MajiroScript(), [".mjo"], [],
            CreateWithEncoding: (source, output) => new MajiroScript(source, output)),
        new("Musica", () => new MusicaScript(), [".sc"], []),
        new("Mware", () => new MwareScript(), [".nut"], []),
        new("Propeller", () => new PropellerScript(), [".msc"], []),
        new("Qlie", () => new QlieScript(), [".s"], []),
        new("RealLive", () => new RealLiveScript(), [".rl", ".txt"], []),
        new("Renpy", () => new RenpyScript(), [".rpy"], []),
        new("ShSystem", () => new ShSystemScript(), [".hst"], []),
        new("SilkysMap", () => new SilkysMapScript(), [".map"], []),
        new("SilkysMes", () => new SilkysMesScript(), [".mes"], []),
        new("Softpal", () => new SoftpalScript(), [".src"], ["TEXT.DAT", "POINT.DAT"]),
        new("SystemNnnDev", () => new SystemNnnDevScript(), [".nnn"], []),
        new("SystemNnnRelease", () => new SystemNnnReleaseScript(), [".spt"], []),
        new("TmrHiroAdvSystemCode", () => new TmrHiroAdvSystemCodeScript(), [".srp"], []),
        new("TmrHiroAdvSystemText", () => new TmrHiroAdvSystemTextScript(), ["", ".dat", ".txt"], []),
        new("Whale", () => new WhaleScript(), [".txt", ""], [], WhaleScript.HasScriptEvidence),
        new("Yuris", () => new YurisScript(), [".ybn"], ["ysc.ybn"],
            CreateWithEncoding: (source, output) => new YurisScript(source, output))
    ];

    private static bool MatchesTxtSyntax(string path, string pattern)
    {
        if (!Path.GetExtension(path).Equals(".txt", StringComparison.OrdinalIgnoreCase)) return true;
        byte[] bytes = File.ReadAllBytes(path);
        string text;
        if (bytes.AsSpan().StartsWith(new byte[] { 0xFF, 0xFE })) text = Encoding.Unicode.GetString(bytes);
        else if (bytes.AsSpan().StartsWith(new byte[] { 0xEF, 0xBB, 0xBF })) text = new UTF8Encoding(false, true).GetString(bytes);
        else text = VNTextPatch.Shared.Util.StringUtil.SjisEncoding.GetString(bytes);
        return Regex.IsMatch(text, pattern);
    }
}
