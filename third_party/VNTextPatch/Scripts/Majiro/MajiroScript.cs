using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text;
using System.Text.RegularExpressions;
using VNTextPatch.Shared.Util;

namespace VNTextPatch.Shared.Scripts.Majiro
{
    public class MajiroScript : IScript
    {
        public string Extension => ".mjo";

        private readonly Encoding _sourceEncoding;
        private readonly Encoding _outputEncoding;

        public MajiroScript() : this(StringUtil.SjisEncoding, StringUtil.SjisEncoding) { }

        public MajiroScript(Encoding sourceEncoding, Encoding outputEncoding)
        {
            _sourceEncoding = sourceEncoding;
            _outputEncoding = outputEncoding;
        }

        private byte[] _data = [];
        private int _codeOffset;
        private int _codeSize;
        private int _entryPointAddr;
        private readonly List<int> _functionAddrs = new List<int>();
        private readonly List<int> _absoluteAddressOffsets = new List<int>();
        private readonly List<int> _relativeAddressOffsets = new List<int>();
        private readonly List<MajiroTextCodeRange> _textCodeRanges = new List<MajiroTextCodeRange>();
        private readonly List<int> _lineMarkers = new();

        public void Load(ScriptLocation location)
        {
            _data = File.ReadAllBytes(location.ToFilePath());
            _functionAddrs.Clear();
            _absoluteAddressOffsets.Clear();
            _relativeAddressOffsets.Clear();
            _textCodeRanges.Clear();
            _lineMarkers.Clear();

            Stream stream = new MemoryStream(_data);
            ReadHeader(stream, out bool encrypted);
            if (encrypted)
                Decrypt();

            ReadCode(stream);
        }

        public IEnumerable<ScriptString> GetStrings()
        {
            return _textCodeRanges.SelectMany(GetScriptStrings);
        }

        private static IEnumerable<ScriptString> GetScriptStrings(MajiroTextCodeRange range)
        {
            switch (range.Type)
            {
                case MajiroTextCodeType.Ldstr:
                    yield return new ScriptString(range.Text, ScriptStringType.Message);
                    break;

                case MajiroTextCodeType.Text:
                    Match match = Regex.Match(range.Text, @"^(?:(?<name>[^「」\r\n]+)「(?<message>.+?)」?(?:\r\n|$))+$", RegexOptions.Singleline);
                    if (!match.Success)
                        yield return new ScriptString(range.Text, ScriptStringType.Message);

                    for (int i = 0; i < match.Groups["name"].Captures.Count; i++)
                    {
                        yield return new ScriptString(match.Groups["name"].Captures[i].Value, ScriptStringType.CharacterName);
                        yield return new ScriptString(match.Groups["message"].Captures[i].Value, ScriptStringType.Message);
                    }
                    break;
            }
        }

        private void ReadHeader(Stream stream, out bool encrypted)
        {
            BinaryReader reader = new BinaryReader(stream);

            string signature = Encoding.ASCII.GetString(reader.ReadBytes(0x10));

            _absoluteAddressOffsets.Add((int)stream.Position);
            _entryPointAddr = reader.ReadInt32();

            int numLines = reader.ReadInt32();

            int numFunctions = reader.ReadInt32();
            for (int i = 0; i < numFunctions; i++)
            {
                int nameHash = reader.ReadInt32();
                _absoluteAddressOffsets.Add((int)stream.Position);
                int addr = reader.ReadInt32();
                _functionAddrs.Add(addr);
            }

            _codeSize = reader.ReadInt32();
            _codeOffset = (int)stream.Position;
            if (_codeOffset + _codeSize != stream.Length)
                throw new InvalidDataException();

            switch (signature)
            {
                case "MajiroObjV1.000\0":
                    encrypted = false;
                    break;

                case "MajiroObjX1.000\0":
                    encrypted = true;
                    break;

                default:
                    throw new InvalidDataException("Invalid Majiro signature in .mjo file");
            }
        }

        private void ReadCode(Stream stream)
        {
            // A branch may enter an argument list or a ruby expression from either direction.
            // Identify those boundaries before combining instructions into editable text.
            var entries = new SortedSet<int>(_functionAddrs) { _entryPointAddr };
            var blockStarts = entries.Select(address => _codeOffset + address).ToHashSet();
            var instructions = new List<(int Start, int End, short Opcode, List<object> Operands)>();
            var disassembler = new MajiroDisassembler(stream, _sourceEncoding);
            disassembler.RelativeAddressEncountered += offset =>
            {
                _relativeAddressOffsets.Add(offset);
                int target = offset + 4 + BitConverter.ToInt32(_data, offset);
                blockStarts.Add(target);
                entries.Add(target - _codeOffset);
            };

            while (entries.Count != 0)
            {
                int address = entries.Min;
                entries.Remove(address);
                if (address < stream.Position - _codeOffset)
                    continue;
                stream.Position = _codeOffset + address;
                while (stream.Position < stream.Length)
                {
                    int start = (int)stream.Position;
                    var (opcode, operands) = disassembler.ReadInstruction();
                    instructions.Add((start, (int)stream.Position, opcode, operands));
                    if (opcode == MajiroOpcodes.Ret)
                        break;
                }
            }

            // Track direct argument pushes in stack order. A null is a known argument
            // position whose value is calculated at runtime or is not a literal string.
            var arguments = new List<MajiroTextCodeRange?>();
            string? currentText = null;
            int textStart = 0;
            int textEnd = 0;

            void FinishText()
            {
                if (!string.IsNullOrWhiteSpace(currentText))
                {
                    // Keep the established extracted text identity while retaining
                    // surrounding layout when this range is rewritten.
                    int start = currentText.Length - currentText.AsSpan().TrimStart().Length;
                    int end = currentText.AsSpan().TrimEnd().Length;
                    _textCodeRanges.Add(new MajiroTextCodeRange(textStart, textEnd - textStart,
                        currentText[start..end], MajiroTextCodeType.Text,
                        currentText[..start], currentText[end..]));
                }
                currentText = null;
            }

            void AppendText(int start, int end, string value)
            {
                if (currentText != null && textEnd != start)
                    FinishText();
                if (currentText == null)
                    textStart = start;
                currentText += value;
                textEnd = end;
            }

            foreach (var (start, end, opcode, operands) in instructions)
            {
                if (blockStarts.Contains(start))
                {
                    FinishText();
                    arguments.Clear();
                }
                switch (opcode)
                {
                    case MajiroOpcodes.Ldstr:
                        arguments.Add(new MajiroTextCodeRange(start, end - start, (string)operands[0], MajiroTextCodeType.Ldstr));
                        break;

                    case MajiroOpcodes.LdcI:
                    case MajiroOpcodes.Ld:
                    case MajiroOpcodes.LdcR:
                        FinishText();
                        arguments.Add(null);
                        break;

                    case MajiroOpcodes.Text:
                        arguments.Clear();
                        AppendText(start, end, (string)operands[0]);
                        break;

                    case MajiroOpcodes.Line:
                        _lineMarkers.Add(start);
                        if (currentText != null && textEnd == start)
                            textEnd = end;
                        break;

                    case MajiroOpcodes.Proc:
                        if (currentText != null && textEnd == start)
                            textEnd = end;
                        break;

                    case MajiroOpcodes.Ctrl when (string)operands[0] == "n":
                        arguments.Clear();
                        AppendText(start, end, "\r\n");
                        break;

                    case MajiroOpcodes.Ctrl when (string)operands[0] == "d" && arguments.Count > 0
                             && arguments[^1] is { } literal && literal.Offset + literal.Length == start:
                        AppendText(literal.Offset, end, literal.Text);
                        arguments.Clear();
                        break;

                    case MajiroOpcodes.Callp when (int)operands[0] == MajiroSyscalls.Ruby && (int)operands[2] == 2
                             && arguments.Count >= 2 && arguments[^2] is { } baseText && arguments[^1] is { } reading
                             && baseText.Offset + baseText.Length == reading.Offset && reading.Offset + reading.Length == start:
                        AppendText(baseText.Offset, end, $"[{baseText.Text}/{reading.Text}]");
                        arguments.Clear();
                        break;

                    default:
                        FinishText();
                        if (opcode == MajiroOpcodes.Call || opcode == MajiroOpcodes.Callp)
                            ReadLiteralArguments((int)operands[0], (int)operands[2], arguments);
                        arguments.Clear();
                        break;
                }
            }
            FinishText();
        }

        private void ReadLiteralArguments(int function, int count, List<MajiroTextCodeRange?> arguments)
        {
            // Only the known suffix can be assigned argument positions after a branch or
            // unrecognised expression. SelectMenu takes alternating conditions and labels.
            int known = Math.Min(count, arguments.Count);
            for (int i = count - known; i < count; i++)
            {
                if (arguments[arguments.Count - count + i] is not { } literal)
                    continue;
                bool displayed = function switch
                {
                    MajiroSyscalls.Select1 => true,
                    MajiroSyscalls.Select2 => i < count - 2,
                    MajiroSyscalls.SelectMenu => count % 2 == 0 && i % 2 == 1,
                    MajiroSyscalls.OkMessageBox or MajiroSyscalls.YesNoMessageBox => i == count - 1,
                    MajiroSyscalls.Ruby => count == 2,
                    _ => false,
                };
                if (displayed)
                    _textCodeRanges.Add(literal);
            }
        }

        public void WritePatched(IEnumerable<ScriptString> strings, ScriptLocation location)
        {
            using Stream inputStream = new MemoryStream(_data);
            using MemoryStream outputStream = new MemoryStream(_data.Length);
            BinaryPatcher patcher = new BinaryPatcher(inputStream, outputStream, a => _codeOffset + a, o => o - _codeOffset);

            int removedLines = WriteStrings(patcher, strings);
            PatchHeader(patcher, removedLines);
            PatchAddresses(patcher);
            if (_data[9] == (byte)'X')
                BinaryUtil.Xor(outputStream.GetBuffer(), _codeOffset, checked((int)outputStream.Length) - _codeOffset, GetEncryptionTable());
            using Stream destination = File.Create(location.ToFilePath());
            outputStream.WriteTo(destination);
        }

        private int WriteStrings(BinaryPatcher patcher, IEnumerable<ScriptString> strings)
        {
            int removedLines = 0;
            Regex rubyRegex = new Regex(@"\[(.+?)\]");
            using IEnumerator<ScriptString> stringEnumerator = strings.GetEnumerator();
            foreach (MajiroTextCodeRange range in _textCodeRanges)
            {
                string? newText = null;
                bool changed = false;
                foreach (ScriptString origString in GetScriptStrings(range))
                {
                    if (!stringEnumerator.MoveNext())
                        throw new InvalidDataException("Not enough strings in translation");

                    ScriptString newString = stringEnumerator.Current;
                    if (newString.Type != origString.Type)
                        throw new InvalidDataException("Translation string type doesn't match original");
                    changed |= newString.Text != origString.Text;

                    switch (newString.Type)
                    {
                        case ScriptStringType.CharacterName:
                            if (newText != null)
                                newText += "\r\n";

                            newText += newString.Text;
                            break;

                        case ScriptStringType.Message:
                            if (newText == null)
                                newText = MonospaceWordWrapper.Default.Wrap(newString.Text, rubyRegex);
                            else
                                newText += $"「{MonospaceWordWrapper.Default.Wrap(stringEnumerator.Current.Text, rubyRegex)}」";

                            break;
                    }
                }

                if (!changed)
                    continue;
                removedLines += LineIndex(range.Offset + range.Length) - LineIndex(range.Offset);
                patcher.CopyUpTo(range.Offset);

                byte[] newCode = range.Type switch
                                 {
                                     MajiroTextCodeType.Ldstr => AssembleLdstr(newText!),
                                     MajiroTextCodeType.Text => AssembleText(range.LeadingWhitespace + newText! + range.TrailingWhitespace),
                                     _ => throw new InvalidOperationException(
                                        $"Unsupported TextReference type: {range.Type}")
                                 };
                patcher.ReplaceBytes(range.Length, newCode);
            }

            if (stringEnumerator.MoveNext())
                throw new InvalidDataException("Too many strings in translation");

            patcher.CopyUpTo(_data.Length);
            return removedLines;
        }

        private int LineIndex(int offset)
        {
            int index = _lineMarkers.BinarySearch(offset);
            return index >= 0 ? index : ~index;
        }

        private byte[] AssembleLdstr(string text)
        {
            MajiroAssembler assembler = new MajiroAssembler(_outputEncoding);
            assembler.Write(MajiroOpcodes.Ldstr, text);
            return assembler.GetResult();
        }

        private byte[] AssembleText(string text)
        {
            MajiroAssembler assembler = new MajiroAssembler(_outputEncoding);

            string[] lines = text.Split(new[] { "\r\n" }, StringSplitOptions.None);
            for (int i = 0; i < lines.Length; i++)
            {
                string line = lines[i];
                int startIdx = 0;
                foreach (Match rubyMatch in Regex.Matches(line, @"\[([^\[\]/]+)/([^\[\]/]+)\]"))
                {
                    if (startIdx < rubyMatch.Index)
                    {
                        assembler.Write(MajiroOpcodes.Text, line.Substring(startIdx, rubyMatch.Index - startIdx));
                        assembler.Write(MajiroOpcodes.Proc);
                    }

                    assembler.Write(MajiroOpcodes.Ldstr, rubyMatch.Groups[1].Value);
                    assembler.Write(MajiroOpcodes.Ldstr, rubyMatch.Groups[2].Value);
                    assembler.Write(MajiroOpcodes.Callp, MajiroSyscalls.Ruby, 0, 2);

                    startIdx = rubyMatch.Index + rubyMatch.Length;
                }

                if (startIdx < line.Length)
                {
                    assembler.Write(MajiroOpcodes.Text, line.Substring(startIdx));
                    assembler.Write(MajiroOpcodes.Proc);
                }

                if (i < lines.Length - 1)
                    assembler.Write(MajiroOpcodes.Ctrl, "n");
            }

            return assembler.GetResult();
        }

        private void PatchHeader(BinaryPatcher patcher, int removedLines)
        {
            int origNumLines = BitConverter.ToInt32(_data, 0x14);
            int newNumLines = origNumLines - removedLines;
            patcher.PatchInt32(0x14, newNumLines);

            int newCodeSize = (int)patcher.OutputStream.Position - _codeOffset;
            patcher.PatchInt32(_codeOffset - 4, newCodeSize);
        }

        private void PatchAddresses(BinaryPatcher patcher)
        {
            foreach (int offset in _absoluteAddressOffsets)
            {
                patcher.PatchAddress(offset);
            }

            foreach (int offset in _relativeAddressOffsets)
            {
                int origDistance = BitConverter.ToInt32(_data, offset);
                int origTarget = offset + 4 + origDistance;

                int newTarget = patcher.MapOffset(origTarget);
                int newDistance = newTarget - patcher.MapOffset(offset + 4);

                patcher.PatchInt32(offset, newDistance);
            }
        }

        private void Decrypt()
        {
            BinaryUtil.Xor(_data, _codeOffset, _codeSize, GetEncryptionTable());
        }

        private static byte[] GetEncryptionTable()
        {
            MemoryStream stream = new MemoryStream(256 * 4);
            BinaryWriter writer = new BinaryWriter(stream);
            for (int i = 0; i < 256; i++)
            {
                writer.Write(GetEncryptionValue(i));
            }
            return stream.ToArray();
        }

        private static uint GetEncryptionValue(int seed)
        {
            const uint poly = 0xEDB88320;
            uint value = (uint)seed;
            for (int i = 0; i < 8; i++)
            {
                value = (value & 1) != 0 ? (value >> 1) ^ poly : value >> 1;
            }
            return value;
        }

        private readonly struct MajiroTextCodeRange
        {
            public MajiroTextCodeRange(int offset, int length, string text, MajiroTextCodeType type,
                                      string leadingWhitespace = "", string trailingWhitespace = "")
            {
                Offset = offset;
                Length = length;
                Text = text;
                Type = type;
                LeadingWhitespace = leadingWhitespace;
                TrailingWhitespace = trailingWhitespace;
            }

            public readonly int Offset;
            public readonly int Length;
            public readonly string Text;
            public readonly MajiroTextCodeType Type;
            public readonly string LeadingWhitespace;
            public readonly string TrailingWhitespace;
        }

        private enum MajiroTextCodeType
        {
            Ldstr,
            Text
        }
    }
}
