using System;
using System.IO;
using System.Text;
using System.Xml;
using System.Xml.Linq;

namespace NativeScript.Windows.ManifestMerger
{
    internal sealed class ManifestXmlFile
    {
        private ManifestXmlFile(
            XDocument document,
            byte[] originalBytes,
            Encoding encoding,
            string newLineChars)
        {
            Document = document;
            OriginalBytes = originalBytes;
            Encoding = encoding;
            NewLineChars = newLineChars;
        }

        public XDocument Document { get; }

        public byte[] OriginalBytes { get; }

        public Encoding Encoding { get; }

        public string NewLineChars { get; }

        public static ManifestXmlFile Load(string path, LoadOptions loadOptions = LoadOptions.PreserveWhitespace)
        {
            var originalBytes = File.ReadAllBytes(path);
            var (encoding, preambleLength) = DetectEncoding(originalBytes);
            var decoded = encoding.GetString(originalBytes, preambleLength, originalBytes.Length - preambleLength);
            var newLineChars = DetectNewLine(decoded);

            XDocument document;
            using (var stream = new MemoryStream(originalBytes, writable: false))
            {
                document = XDocument.Load(stream, loadOptions);
            }

            return new ManifestXmlFile(document, originalBytes, encoding, newLineChars);
        }

        public byte[] Serialize(XDocument document)
        {
            using var stream = new MemoryStream();
            var settings = new XmlWriterSettings
            {
                Encoding = Encoding,
                OmitXmlDeclaration = document.Declaration == null,
                Indent = false,
                NewLineChars = NewLineChars,
                NewLineHandling = NewLineHandling.Replace
            };

            using (var writer = XmlWriter.Create(stream, settings))
            {
                document.WriteTo(writer);
            }

            return stream.ToArray();
        }

        public bool WriteIfChanged(string targetPath, XDocument document)
        {
            var serialized = Serialize(document);
            if (BytesEqual(OriginalBytes, serialized))
            {
                return false;
            }

            File.WriteAllBytes(targetPath, serialized);
            return true;
        }

        public static string ResolvePath(string path, string? baseDirectory = null)
        {
            var stripped = StripVerbatimPrefix(path);
            if (!Path.IsPathRooted(stripped) && !string.IsNullOrEmpty(baseDirectory))
            {
                stripped = Path.Combine(StripVerbatimPrefix(baseDirectory!), stripped);
            }

            return StripVerbatimPrefix(Path.GetFullPath(stripped));
        }

        public static bool AreSamePath(string left, string right, string? baseDirectory = null)
        {
            return string.Equals(
                ResolvePath(left, baseDirectory),
                ResolvePath(right, baseDirectory),
                StringComparison.OrdinalIgnoreCase);
        }

        public static bool BytesEqual(byte[] left, byte[] right)
        {
            if (left.Length != right.Length)
            {
                return false;
            }

            for (var i = 0; i < left.Length; i++)
            {
                if (left[i] != right[i])
                {
                    return false;
                }
            }

            return true;
        }

        private static string StripVerbatimPrefix(string path)
        {
            if (path.StartsWith(@"\\?\UNC\", StringComparison.OrdinalIgnoreCase))
            {
                return @"\\" + path.Substring(8);
            }

            if (path.StartsWith(@"\\?\", StringComparison.OrdinalIgnoreCase))
            {
                return path.Substring(4);
            }

            return path;
        }

        private static (Encoding Encoding, int PreambleLength) DetectEncoding(byte[] bytes)
        {
            if (bytes.Length >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF)
            {
                return (new UTF8Encoding(encoderShouldEmitUTF8Identifier: true), 3);
            }

            if (bytes.Length >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE
                && !(bytes.Length >= 4 && bytes[2] == 0x00 && bytes[3] == 0x00))
            {
                return (new UnicodeEncoding(bigEndian: false, byteOrderMark: true), 2);
            }

            if (bytes.Length >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF)
            {
                return (new UnicodeEncoding(bigEndian: true, byteOrderMark: true), 2);
            }

            if (bytes.Length >= 2 && bytes[0] == (byte)'<' && bytes[1] == 0x00)
            {
                return (new UnicodeEncoding(bigEndian: false, byteOrderMark: false), 0);
            }

            if (bytes.Length >= 2 && bytes[0] == 0x00 && bytes[1] == (byte)'<')
            {
                return (new UnicodeEncoding(bigEndian: true, byteOrderMark: false), 0);
            }

            return (new UTF8Encoding(encoderShouldEmitUTF8Identifier: false), 0);
        }

        private static string DetectNewLine(string text)
        {
            var lfIndex = text.IndexOf('\n');
            if (lfIndex < 0)
            {
                return Environment.NewLine;
            }

            return lfIndex > 0 && text[lfIndex - 1] == '\r' ? "\r\n" : "\n";
        }
    }
}
