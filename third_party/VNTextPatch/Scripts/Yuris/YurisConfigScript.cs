using System;
using System.Buffers.Binary;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text;
using VNTextPatch.Shared.Util;

namespace VNTextPatch.Shared.Scripts.Yuris
{
    public class YurisConfigScript : IScript
    {
        private const int V2CaptionLengthOffset = 0x40;
        private const int V5CaptionLengthOffset = 0x4C;
        private const uint V2VersionUpperBound = 466;

        public string Extension => ".ybn";

        private byte[]? _data;
        private int _captionLengthOffset;
        private bool _hasCaption;
        private readonly Encoding _readEncoding;
        private readonly Encoding _writeEncoding;
        private int HeaderSize => _captionLengthOffset + sizeof(ushort);

        public YurisConfigScript(Encoding? readEncoding = null, Encoding? writeEncoding = null)
        {
            _readEncoding = readEncoding ?? StringUtil.SjisEncoding;
            _writeEncoding = writeEncoding ?? StringUtil.SjisTunnelEncoding;
        }

        public void Load(ScriptLocation location)
        {
            _data = null;
            _hasCaption = false;

            byte[] data = File.ReadAllBytes(location.ToFilePath());
            if (data.Length < V2CaptionLengthOffset + sizeof(ushort))
                return;

            uint version = BinaryPrimitives.ReadUInt32LittleEndian(data.AsSpan(4, 4));
            bool v2Valid = TryValidateLayout(data, V2CaptionLengthOffset, out bool v2HasCaption);
            bool v5Valid = TryValidateLayout(data, V5CaptionLengthOffset, out bool v5HasCaption);
            if (!v2Valid && !v5Valid)
                return;

            // A V2 caption of 12 bytes has the same total size as a V5 header.
            // Use the established layout version when both length checks succeed.
            bool useV2 = v2Valid && (!v5Valid || version <= V2VersionUpperBound);
            _captionLengthOffset = useV2 ? V2CaptionLengthOffset : V5CaptionLengthOffset;
            _hasCaption = useV2 ? v2HasCaption : v5HasCaption;
            _data = data;
        }

        private bool TryValidateLayout(byte[] data, int captionLengthOffset, out bool hasCaption)
        {
            hasCaption = false;
            int headerSize = captionLengthOffset + sizeof(ushort);
            if (data.Length < headerSize)
                return false;

            ushort captionLength = BinaryPrimitives.ReadUInt16LittleEndian(data.AsSpan(captionLengthOffset, sizeof(ushort)));
            int available = data.Length - headerSize;
            if (available == 0)
            {
                // Header-only variants may use this word for reserved metadata.
                hasCaption = captionLength == 0;
                return true;
            }
            if (available < captionLength || available > ushort.MaxValue)
                return false;
            if (available != captionLength && !IsPrintableCaption(data.AsSpan(headerSize)))
                return false;

            hasCaption = captionLength > 0;
            return true;
        }

        private bool IsPrintableCaption(ReadOnlySpan<byte> bytes)
        {
            try
            {
                string value = _readEncoding.GetString(bytes);
                return value.Length > 0 && value.All(character => !char.IsControl(character) && character != '\uFFFD');
            }
            catch (Exception error) when (error is DecoderFallbackException or InvalidDataException)
            {
                return false;
            }
        }

        public IEnumerable<ScriptString> GetStrings()
        {
            if (_data != null && _hasCaption)
                yield return new ScriptString(_readEncoding.GetString(_data, HeaderSize, _data.Length - HeaderSize), ScriptStringType.Message);
        }

        public void WritePatched(IEnumerable<ScriptString> strings, ScriptLocation location)
        {
            if (_data == null)
                return;
            List<ScriptString> entries = strings.ToList();
            if (!_hasCaption)
            {
                if (entries.Count != 0)
                    throw new InvalidDataException("This header-only YSCF variant has no safely editable caption field.");
                File.WriteAllBytes(location.ToFilePath(), _data);
                return;
            }
            if (entries.Count != 1 || entries[0].Type != ScriptStringType.Message)
                throw new InvalidDataException("Exactly one YSCF caption translation is expected.");

            byte[] captionBytes = _writeEncoding.GetBytes(entries[0].Text);
            if (captionBytes.Length > ushort.MaxValue)
                throw new InvalidDataException("YU-RIS window caption exceeds its 16-bit byte length.");

            using Stream outputStream = File.Open(location.ToFilePath(), FileMode.Create, FileAccess.Write);
            using BinaryWriter writer = new BinaryWriter(outputStream);
            writer.Write(_data, 0, _captionLengthOffset);
            writer.Write((ushort)captionBytes.Length);
            writer.Write(captionBytes);
        }
    }
}
