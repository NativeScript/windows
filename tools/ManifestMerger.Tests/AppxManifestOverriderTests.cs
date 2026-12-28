using System.Text;
using System.Xml.Linq;
using NativeScript.Windows.ManifestMerger;
using Xunit;

namespace ManifestMerger.Tests;

public sealed class AppxManifestOverriderTests : IDisposable
{
    private readonly string _tempDir;

    public AppxManifestOverriderTests()
    {
        _tempDir = Path.Combine(Path.GetTempPath(), "ManifestOverriderTests", Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(_tempDir);
    }

    public void Dispose()
    {
        if (Directory.Exists(_tempDir))
        {
            Directory.Delete(_tempDir, recursive: true);
        }
    }

    private const string TemplateManifest = """
        <?xml version="1.0" encoding="utf-8"?>
        <Package
          xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
          xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
          xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
          IgnorableNamespaces="uap rescap">
          <Identity Name="__APP_IDENTIFIER__" Publisher="CN=__PROJECT_NAME__" Version="1.0.0.0" />
          <Properties>
            <DisplayName>__PROJECT_NAME__</DisplayName>
            <PublisherDisplayName>__PROJECT_NAME__</PublisherDisplayName>
            <Logo>Assets\StoreLogo.png</Logo>
          </Properties>
          <Applications>
            <Application Id="App" Executable="$targetnametoken$.exe" EntryPoint="Windows.FullTrustApplication">
              <uap:VisualElements DisplayName="__PROJECT_NAME__" Square150x150Logo="Assets\Square150x150Logo.png" Square44x44Logo="Assets\Square44x44Logo.png" Description="A NativeScript Windows application" BackgroundColor="#65ADF1">
                <uap:DefaultTile Wide310x150Logo="Assets\Wide310x150Logo.png" />
                <uap:SplashScreen Image="Assets\SplashScreen.png" />
              </uap:VisualElements>
            </Application>
          </Applications>
        </Package>
        """;

    [Fact]
    public void ApplyToFile_UpdatesAllMatchingOverrides_AndDoesNotSynthesizeMissingAttributes()
    {
        var manifestPath = Path.Combine(_tempDir, "Package.appxmanifest");
        File.WriteAllText(manifestPath, TemplateManifest, new UTF8Encoding(encoderShouldEmitUTF8Identifier: false));

        var options = new ManifestOverrideOptions
        {
            AppDisplayName = "My & App",
            AppDescription = "Custom description",
            Square150x150Logo = @"Assets\Custom150.png",
            Square44x44Logo = @"Assets\Custom44.png",
            Wide310x150Logo = @"Assets\CustomWide.png",
            StoreLogo = @"Assets\CustomStore.png",
            LockScreenLogo = @"Assets\CustomLock.png",
            SplashBackgroundColor = "#123456",
            SplashImage = @"Assets\CustomSplash.png"
        };

        var overrider = new AppxManifestOverrider();
        var first = overrider.ApplyToFile(manifestPath, options);

        Assert.Equal(ManifestOverrideStatus.Updated, first.Status);
        Assert.True(first.WroteTarget);
        Assert.Equal(8, first.UpdatedCount);

        var doc = XDocument.Load(manifestPath);
        Assert.Equal("My & App", doc.Descendants().Single(e => e.Name.LocalName == "DisplayName").Value);
        var visualElements = doc.Descendants().Single(e => e.Name.LocalName == "VisualElements");
        Assert.Equal("My & App", (string?)visualElements.Attribute("DisplayName"));
        Assert.Equal("Custom description", (string?)visualElements.Attribute("Description"));
        Assert.Equal(@"Assets\Custom150.png", (string?)visualElements.Attribute("Square150x150Logo"));
        Assert.Equal(@"Assets\Custom44.png", (string?)visualElements.Attribute("Square44x44Logo"));
        Assert.Equal("#123456", (string?)visualElements.Attribute("BackgroundColor"));
        Assert.Null(visualElements.Attribute("StoreLogo"));
        Assert.Null(visualElements.Attribute("LockScreenLogo"));
        Assert.Equal(@"Assets\CustomWide.png", (string?)doc.Descendants().Single(e => e.Name.LocalName == "DefaultTile").Attribute("Wide310x150Logo"));
        Assert.Equal(@"Assets\CustomSplash.png", (string?)doc.Descendants().Single(e => e.Name.LocalName == "SplashScreen").Attribute("Image"));

        // Second identical run must NOT rewrite the file or change mtime.
        var pinnedTime = new DateTime(2024, 3, 4, 5, 6, 7, DateTimeKind.Utc);
        File.SetLastWriteTimeUtc(manifestPath, pinnedTime);

        var second = overrider.ApplyToFile(manifestPath, options);
        Assert.Equal(ManifestOverrideStatus.Unchanged, second.Status);
        Assert.False(second.WroteTarget);
        Assert.Equal(0, second.UpdatedCount);
        Assert.Equal(pinnedTime, File.GetLastWriteTimeUtc(manifestPath));
    }

    [Fact]
    public void ApplyToFile_PreservesUtf8BomLfOnlyAndUtf16LeEncodings()
    {
        // UTF-8 with BOM + CRLF + StoreLogo/LockScreenLogo
        var bomPath = Path.Combine(_tempDir, "Bom.appxmanifest");
        var bomInput = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n" +
            "<Package xmlns=\"http://schemas.microsoft.com/appx/manifest/foundation/windows10\" xmlns:uap=\"http://schemas.microsoft.com/appx/manifest/uap/windows10\">\r\n" +
            "  <Applications>\r\n" +
            "    <Application Id=\"App\">\r\n" +
            "      <uap:VisualElements DisplayName=\"Old\" StoreLogo=\"Assets\\OldStore.png\" LockScreenLogo=\"Assets\\OldLock.png\" />\r\n" +
            "    </Application>\r\n" +
            "  </Applications>\r\n" +
            "</Package>";
        File.WriteAllText(bomPath, bomInput, new UTF8Encoding(encoderShouldEmitUTF8Identifier: true));

        var bomResult = new AppxManifestOverrider().ApplyToFile(bomPath, new ManifestOverrideOptions
        {
            StoreLogo = @"Assets\NewStore.png",
            LockScreenLogo = @"Assets\NewLock.png"
        });
        Assert.Equal(ManifestOverrideStatus.Updated, bomResult.Status);
        Assert.Equal(2, bomResult.UpdatedCount);
        var bomBytes = File.ReadAllBytes(bomPath);
        Assert.True(bomBytes.Length >= 3 && bomBytes[0] == 0xEF && bomBytes[1] == 0xBB && bomBytes[2] == 0xBF);
        Assert.StartsWith("<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n<Package", File.ReadAllText(bomPath));

        // LF-only BOM-less UTF-8
        var lfPath = Path.Combine(_tempDir, "Lf.appxmanifest");
        var lfInput = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n" +
            "<Package xmlns=\"http://schemas.microsoft.com/appx/manifest/foundation/windows10\" xmlns:uap=\"http://schemas.microsoft.com/appx/manifest/uap/windows10\">\n" +
            "  <Applications>\n" +
            "    <Application Id=\"App\">\n" +
            "      <uap:VisualElements DisplayName=\"Old\" />\n" +
            "    </Application>\n" +
            "  </Applications>\n" +
            "</Package>\n";
        File.WriteAllText(lfPath, lfInput, new UTF8Encoding(encoderShouldEmitUTF8Identifier: false));

        var lfResult = new AppxManifestOverrider().ApplyToFile(lfPath, new ManifestOverrideOptions { AppDisplayName = "New" });
        Assert.Equal(ManifestOverrideStatus.Updated, lfResult.Status);
        var lfBytes = File.ReadAllBytes(lfPath);
        Assert.False(lfBytes.Length >= 3 && lfBytes[0] == 0xEF && lfBytes[1] == 0xBB && lfBytes[2] == 0xBF);
        var lfText = Encoding.UTF8.GetString(lfBytes);
        Assert.DoesNotContain("\r\n", lfText);
        Assert.Contains("DisplayName=\"New\"", lfText);

        // UTF-16LE with BOM
        var utf16Path = Path.Combine(_tempDir, "Utf16.appxmanifest");
        var utf16Encoding = new UnicodeEncoding(bigEndian: false, byteOrderMark: true);
        var utf16Input = "<?xml version=\"1.0\" encoding=\"utf-16\"?>\r\n" +
            "<Package xmlns=\"http://schemas.microsoft.com/appx/manifest/foundation/windows10\" xmlns:uap=\"http://schemas.microsoft.com/appx/manifest/uap/windows10\">\r\n" +
            "  <Applications>\r\n" +
            "    <Application Id=\"App\">\r\n" +
            "      <uap:VisualElements DisplayName=\"Old\" />\r\n" +
            "    </Application>\r\n" +
            "  </Applications>\r\n" +
            "</Package>\r\n";
        File.WriteAllText(utf16Path, utf16Input, utf16Encoding);

        var utf16Result = new AppxManifestOverrider().ApplyToFile(utf16Path, new ManifestOverrideOptions { AppDisplayName = "NewUtf16" });
        Assert.Equal(ManifestOverrideStatus.Updated, utf16Result.Status);
        var utf16Bytes = File.ReadAllBytes(utf16Path);
        Assert.True(utf16Bytes.Length >= 2 && utf16Bytes[0] == 0xFF && utf16Bytes[1] == 0xFE);
        var utf16Text = utf16Encoding.GetString(utf16Bytes, 2, utf16Bytes.Length - 2);
        Assert.Contains("\r\n", utf16Text);
        Assert.Contains("DisplayName=\"NewUtf16\"", utf16Text);
    }

    [Fact]
    public void ApplyToFile_MissingTarget_ReturnsTargetMissing()
    {
        var missingPath = Path.Combine(_tempDir, "Missing.appxmanifest");
        var result = new AppxManifestOverrider().ApplyToFile(missingPath, new ManifestOverrideOptions { AppDisplayName = "Test" });

        Assert.Equal(ManifestOverrideStatus.TargetMissing, result.Status);
        Assert.False(result.WroteTarget);
        Assert.False(File.Exists(missingPath));
    }

    [Fact]
    public void MergeAppxManifestTask_OverridesOnlyWithoutSourceManifest_IsIdempotent()
    {
        var manifestPath = Path.Combine(_tempDir, "Package.appxmanifest");
        File.WriteAllText(manifestPath, TemplateManifest, new UTF8Encoding(encoderShouldEmitUTF8Identifier: false));

        var engine = new StubBuildEngine();
        var task1 = new MergeAppxManifest
        {
            BuildEngine = engine,
            SourceManifest = Path.Combine(_tempDir, "NonExistent.appxmanifest"),
            TargetManifest = manifestPath,
            AppDisplayName = "TaskApp",
            AppDescription = "Task Desc",
            SplashBackgroundColor = "#000000"
        };
        Assert.True(task1.Execute());
        Assert.True(task1.WroteTarget);

        var pinnedTime = new DateTime(2024, 7, 8, 9, 10, 11, DateTimeKind.Utc);
        File.SetLastWriteTimeUtc(manifestPath, pinnedTime);

        var task2 = new MergeAppxManifest
        {
            BuildEngine = engine,
            SourceManifest = Path.Combine(_tempDir, "NonExistent.appxmanifest"),
            TargetManifest = manifestPath,
            AppDisplayName = "TaskApp",
            AppDescription = "Task Desc",
            SplashBackgroundColor = "#000000"
        };
        Assert.True(task2.Execute());
        Assert.False(task2.WroteTarget);
        Assert.Equal(pinnedTime, File.GetLastWriteTimeUtc(manifestPath));
    }
}
