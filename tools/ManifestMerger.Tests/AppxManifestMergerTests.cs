using System.Text;
using System.Xml.Linq;
using NativeScript.Windows.ManifestMerger;
using Xunit;

namespace ManifestMerger.Tests;

public sealed class AppxManifestMergerTests : IDisposable
{
    private readonly string _tempDir;

    public AppxManifestMergerTests()
    {
        _tempDir = Path.Combine(Path.GetTempPath(), "ManifestMergerTests", Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(_tempDir);
    }

    public void Dispose()
    {
        if (Directory.Exists(_tempDir))
        {
            Directory.Delete(_tempDir, recursive: true);
        }
    }

    private string WriteManifest(string fileName, string content, Encoding? encoding = null, DateTime? fixedTimestampUtc = null)
    {
        var path = Path.Combine(_tempDir, fileName);
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        File.WriteAllText(path, content, encoding ?? new UTF8Encoding(encoderShouldEmitUTF8Identifier: false));
        if (fixedTimestampUtc.HasValue)
        {
            File.SetLastWriteTimeUtc(path, fixedTimestampUtc.Value);
        }
        return path;
    }

    [Fact]
    public void MergeVisualElements_MergesAttributesAndChildren()
    {
        var source = XDocument.Parse("""
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
              <Applications>
                <Application>
                  <uap:VisualElements DisplayName="Source App" Description="Source description">
                    <uap:SplashScreen Image="Assets\SplashScreen.png" />
                  </uap:VisualElements>
                </Application>
              </Applications>
            </Package>
            """);
        var target = XDocument.Parse("""
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
              <Applications>
                <Application Id="App">
                  <uap:VisualElements DisplayName="Target App">
                    <uap:DefaultTile Wide310x150Logo="Assets\Wide.png" />
                  </uap:VisualElements>
                </Application>
              </Applications>
            </Package>
            """);

        new AppxManifestMerger().Merge(source, target);

        var visualElements = target.Descendants().Single(e => e.Name.LocalName == "VisualElements");
        Assert.Equal("Source App", (string?)visualElements.Attribute("DisplayName"));
        Assert.Equal("Source description", (string?)visualElements.Attribute("Description"));
        Assert.Single(visualElements.Elements().Where(e => e.Name.LocalName == "DefaultTile"));
        Assert.Single(visualElements.Elements().Where(e => e.Name.LocalName == "SplashScreen"));
    }

    [Fact]
    public void MergeVisualElements_MatchesApplicationById()
    {
        var source = XDocument.Parse("""
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
              <Applications>
                <Application Id="Second">
                  <uap:VisualElements DisplayName="Second Source" />
                </Application>
              </Applications>
            </Package>
            """);
        var target = XDocument.Parse("""
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
              <Applications>
                <Application Id="First">
                  <uap:VisualElements DisplayName="First Target" />
                </Application>
                <Application Id="Second">
                  <uap:VisualElements DisplayName="Second Target" />
                </Application>
              </Applications>
            </Package>
            """);

        new AppxManifestMerger().Merge(source, target);

        var apps = target.Descendants().Where(e => e.Name.LocalName == "Application").ToList();
        Assert.Equal("First Target", (string?)apps[0].Elements().Single(e => e.Name.LocalName == "VisualElements").Attribute("DisplayName"));
        Assert.Equal("Second Source", (string?)apps[1].Elements().Single(e => e.Name.LocalName == "VisualElements").Attribute("DisplayName"));
    }

    [Fact]
    public void MergeCapabilities_DoesNotNestCapabilities()
    {
        var source = XDocument.Parse("""
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities">
              <Capabilities>
                <Capability Name="internetClient" />
                <rescap:Capability Name="runFullTrust" />
              </Capabilities>
            </Package>
            """);
        var target = XDocument.Parse("""
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities">
              <Capabilities>
                <Capability Name="internetClient" />
              </Capabilities>
            </Package>
            """);

        new AppxManifestMerger().Merge(source, target);

        var capabilities = target.Root!.Elements().Single(e => e.Name.LocalName == "Capabilities");
        Assert.Empty(capabilities.Elements().Where(e => e.Name.LocalName == "Capabilities"));
        Assert.Equal(2, capabilities.Elements().Count());
    }

    [Fact]
    public void MergeTopLevelSections_AddsMissingExtensionsOnlyOnce()
    {
        var source = XDocument.Parse("""
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
              <Extensions>
                <uap:Extension Category="windows.protocol" />
              </Extensions>
            </Package>
            """);
        var target = XDocument.Parse("""
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
              <Extensions>
                <uap:Extension Category="windows.fileTypeAssociation" />
              </Extensions>
            </Package>
            """);

        var merger = new AppxManifestMerger();
        merger.Merge(source, target);
        merger.Merge(source, target);

        var extensions = target.Root!.Elements().Single(e => e.Name.LocalName == "Extensions");
        Assert.Equal(2, extensions.Elements().Count());
    }

    [Fact]
    public void Merge_ReportsConflictingAttributeOverwrites()
    {
        var source = XDocument.Parse("""
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
              <Applications>
                <Application>
                  <uap:VisualElements DisplayName="Source App" />
                </Application>
              </Applications>
            </Package>
            """);
        var target = XDocument.Parse("""
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
              <Applications>
                <Application Id="App">
                  <uap:VisualElements DisplayName="Target App" />
                </Application>
              </Applications>
            </Package>
            """);

        var plan = new AppxManifestMerger().Merge(source, target);

        Assert.Contains(plan.Diagnostics, d => d.Code == ManifestDiagnosticCodes.AttributeOverwrite);
        Assert.Contains(plan.Changes, c => c.Kind == ManifestChangeKind.ReplaceAttribute);
    }

    [Fact]
    public void Diff_DoesNotMutateTarget()
    {
        var source = XDocument.Parse("""
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
              <Capabilities>
                <Capability Name="internetClient" />
              </Capabilities>
            </Package>
            """);
        var target = XDocument.Parse("""
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
            </Package>
            """);

        var before = target.ToString(SaveOptions.DisableFormatting);
        var plan = new AppxManifestMerger().Diff(source, target);

        Assert.Contains(plan.Changes, c => c.Kind == ManifestChangeKind.AddElement);
        Assert.Equal(before, target.ToString(SaveOptions.DisableFormatting));
    }

    [Fact]
    public void DiffFiles_DoesNotMutateTargetFile()
    {
        var sourcePath = WriteManifest("Source.appxmanifest", """
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
              <Capabilities>
                <Capability Name="internetClient" />
              </Capabilities>
            </Package>
            """);
        var targetPath = WriteManifest("Package.appxmanifest", """
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
            </Package>
            """);

        var before = File.ReadAllText(targetPath);
        var plan = new AppxManifestMerger().DiffFiles(sourcePath, targetPath);

        Assert.Contains(plan.Changes, c => c.Kind == ManifestChangeKind.AddElement);
        Assert.Equal(before, File.ReadAllText(targetPath));
    }

    [Fact]
    public void Validation_ReportsUnsafeManifest()
    {
        var manifest = XDocument.Parse("""
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
              <Applications>
                <Application />
              </Applications>
              <Capabilities>
                <Capabilities />
              </Capabilities>
            </Package>
            """);

        var diagnostics = new AppxManifestValidator().Validate(manifest);

        Assert.Contains(diagnostics, d => d.Severity == ManifestDiagnosticSeverity.Error);
        Assert.Contains(diagnostics, d => d.Message.Contains("VisualElements"));
    }

    [Fact]
    public void ValidationFailure_PreventsFileWriteAndPreservesMtime()
    {
        var oldTime = new DateTime(2024, 1, 1, 0, 0, 0, DateTimeKind.Utc);
        var sourcePath = WriteManifest("Source.appxmanifest", """
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
              <Capabilities>
                <Capabilities />
              </Capabilities>
            </Package>
            """);
        var targetPath = WriteManifest("Package.appxmanifest", """
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
              <Applications>
                <Application Id="App">
                  <VisualElements DisplayName="Target" />
                </Application>
              </Applications>
            </Package>
            """, fixedTimestampUtc: oldTime);

        var before = File.ReadAllText(targetPath);
        var result = new AppxManifestMerger().MergeFiles(sourcePath, targetPath, new ManifestMergeOptions { ValidateMergedManifest = true });

        Assert.Equal(ManifestMergeStatus.ValidationFailed, result.Status);
        Assert.False(result.WroteTarget);
        Assert.True(result.Plan.HasErrors);
        Assert.Equal(before, File.ReadAllText(targetPath));
        Assert.Equal(oldTime, File.GetLastWriteTimeUtc(targetPath));
    }

    [Fact]
    public void MissingSourceFile_DoesNotWriteTarget()
    {
        var oldTime = new DateTime(2024, 1, 1, 0, 0, 0, DateTimeKind.Utc);
        var targetPath = WriteManifest("Package.appxmanifest", "<Package />", fixedTimestampUtc: oldTime);

        var result = new AppxManifestMerger().MergeFiles(Path.Combine(_tempDir, "Missing.appxmanifest"), targetPath);

        Assert.Equal(ManifestMergeStatus.SourceMissing, result.Status);
        Assert.False(result.WroteTarget);
        Assert.Equal("<Package />", File.ReadAllText(targetPath));
        Assert.Equal(oldTime, File.GetLastWriteTimeUtc(targetPath));
    }

    [Fact]
    public void MergeFiles_SelfMerge_IncludingVerbatimAndRelativePaths_IsNoOpAndPreservesMtime()
    {
        var oldTime = new DateTime(2024, 2, 3, 4, 5, 6, DateTimeKind.Utc);
        var targetPath = WriteManifest("Package.appxmanifest", """
            <?xml version="1.0" encoding="utf-8"?>
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
              <Capabilities>
                <Capability Name="internetClient" />
              </Capabilities>
            </Package>
            """, fixedTimestampUtc: oldTime);

        var merger = new AppxManifestMerger();

        // Case-different + dot segment
        var dotResult = merger.MergeFiles(Path.Combine(_tempDir, ".", "package.appxmanifest"), targetPath);
        Assert.Equal(ManifestMergeStatus.SameFile, dotResult.Status);
        Assert.False(dotResult.WroteTarget);
        Assert.Equal(oldTime, File.GetLastWriteTimeUtc(targetPath));

        // Windows verbatim \\?\ prefix
        var verbatimPath = @"\\?\" + Path.GetFullPath(targetPath);
        var verbatimResult = merger.MergeFiles(verbatimPath, targetPath);
        Assert.Equal(ManifestMergeStatus.SameFile, verbatimResult.Status);
        Assert.False(verbatimResult.WroteTarget);
        Assert.Equal(oldTime, File.GetLastWriteTimeUtc(targetPath));

        // Relative path resolved against target directory (not process CWD)
        var relativeResult = merger.MergeFiles("Package.appxmanifest", targetPath);
        Assert.Equal(ManifestMergeStatus.SameFile, relativeResult.Status);
        Assert.False(relativeResult.WroteTarget);
        Assert.Equal(oldTime, File.GetLastWriteTimeUtc(targetPath));
    }

    [Fact]
    public void MergeFiles_VerbatimSourceAndTargetPaths_LoadAndMergeWithoutUriFormatException()
    {
        var sourcePath = WriteManifest("Source.appxmanifest", """
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
              <Capabilities>
                <Capability Name="picturesLibrary" />
              </Capabilities>
            </Package>
            """);
        var targetPath = WriteManifest("Package.appxmanifest", """
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
              <Capabilities>
                <Capability Name="internetClient" />
              </Capabilities>
            </Package>
            """);

        var verbatimSource = @"\\?\" + Path.GetFullPath(sourcePath);
        var verbatimTarget = @"\\?\" + Path.GetFullPath(targetPath);

        var result = new AppxManifestMerger().MergeFiles(verbatimSource, verbatimTarget);
        Assert.Equal(ManifestMergeStatus.Merged, result.Status);
        Assert.True(result.WroteTarget);
        Assert.Contains("picturesLibrary", File.ReadAllText(targetPath));
    }

    [Fact]
    public void MergeFiles_SecondIdenticalMerge_SkipsWriteAndPreservesMtime()
    {
        var sourcePath = WriteManifest("AppResources.appxmanifest", """
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10" xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities">
              <Applications>
                <Application Id="App">
                  <uap:VisualElements DisplayName="Merged App" />
                </Application>
              </Applications>
              <Capabilities>
                <rescap:Capability Name="runFullTrust" />
              </Capabilities>
            </Package>
            """);
        var targetPath = WriteManifest("Package.appxmanifest", """
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10" xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities">
              <Applications>
                <Application Id="App">
                  <uap:VisualElements DisplayName="Original App" Description="Keep me" />
                </Application>
              </Applications>
              <Capabilities>
                <Capability Name="internetClient" />
              </Capabilities>
            </Package>
            """);

        var merger = new AppxManifestMerger();

        var first = merger.MergeFiles(sourcePath, targetPath);
        Assert.Equal(ManifestMergeStatus.Merged, first.Status);
        Assert.True(first.WroteTarget);

        var pinnedTime = new DateTime(2024, 5, 6, 7, 8, 9, DateTimeKind.Utc);
        File.SetLastWriteTimeUtc(targetPath, pinnedTime);

        var second = merger.MergeFiles(sourcePath, targetPath);
        Assert.Equal(ManifestMergeStatus.Unchanged, second.Status);
        Assert.False(second.WroteTarget);
        Assert.Equal(pinnedTime, File.GetLastWriteTimeUtc(targetPath));
    }

    [Fact]
    public void MergeFiles_PreservesLfOnlyBomLessAndUtf16LeEncodings()
    {
        var sourcePath = WriteManifest("Source.appxmanifest", """
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
              <Applications>
                <Application Id="App">
                  <uap:VisualElements DisplayName="Updated" />
                </Application>
              </Applications>
            </Package>
            """);

        // LF-only, BOM-less UTF-8
        var lfContent = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n" +
            "<Package xmlns=\"http://schemas.microsoft.com/appx/manifest/foundation/windows10\" xmlns:uap=\"http://schemas.microsoft.com/appx/manifest/uap/windows10\">\n" +
            "  <Applications>\n" +
            "    <Application Id=\"App\">\n" +
            "      <uap:VisualElements DisplayName=\"Old\" />\n" +
            "    </Application>\n" +
            "  </Applications>\n" +
            "</Package>\n";
        var lfTarget = WriteManifest("LfPackage.appxmanifest", lfContent, new UTF8Encoding(false));

        var lfRes = new AppxManifestMerger().MergeFiles(sourcePath, lfTarget);
        Assert.Equal(ManifestMergeStatus.Merged, lfRes.Status);
        var lfBytes = File.ReadAllBytes(lfTarget);
        Assert.False(lfBytes.Length >= 3 && lfBytes[0] == 0xEF && lfBytes[1] == 0xBB && lfBytes[2] == 0xBF);
        var lfText = Encoding.UTF8.GetString(lfBytes);
        Assert.DoesNotContain("\r\n", lfText);
        Assert.Contains("\n", lfText);
        Assert.Contains("DisplayName=\"Updated\"", lfText);

        // UTF-16LE with BOM and CRLF
        var utf16Content = "<?xml version=\"1.0\" encoding=\"utf-16\"?>\r\n" +
            "<Package xmlns=\"http://schemas.microsoft.com/appx/manifest/foundation/windows10\" xmlns:uap=\"http://schemas.microsoft.com/appx/manifest/uap/windows10\">\r\n" +
            "  <Applications>\r\n" +
            "    <Application Id=\"App\">\r\n" +
            "      <uap:VisualElements DisplayName=\"Old\" />\r\n" +
            "    </Application>\r\n" +
            "  </Applications>\r\n" +
            "</Package>\r\n";
        var utf16Encoding = new UnicodeEncoding(bigEndian: false, byteOrderMark: true);
        var utf16Target = WriteManifest("Utf16Package.appxmanifest", utf16Content, utf16Encoding);

        var utf16Res = new AppxManifestMerger().MergeFiles(sourcePath, utf16Target);
        Assert.Equal(ManifestMergeStatus.Merged, utf16Res.Status);
        var utf16Bytes = File.ReadAllBytes(utf16Target);
        Assert.True(utf16Bytes.Length >= 2 && utf16Bytes[0] == 0xFF && utf16Bytes[1] == 0xFE);
        var utf16Text = utf16Encoding.GetString(utf16Bytes, 2, utf16Bytes.Length - 2);
        Assert.Contains("\r\n", utf16Text);
        Assert.Contains("DisplayName=\"Updated\"", utf16Text);
    }

    [Fact]
    public void MergeAppxManifestTask_MalformedSourceXml_LeavesTargetUntouchedEvenWithOverrides()
    {
        var pinnedTime = new DateTime(2024, 4, 5, 6, 7, 8, DateTimeKind.Utc);
        var targetContent = """
            <?xml version="1.0" encoding="utf-8"?>
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
              <Properties>
                <DisplayName>Original</DisplayName>
              </Properties>
              <Applications>
                <Application Id="App">
                  <uap:VisualElements DisplayName="Original" />
                </Application>
              </Applications>
            </Package>
            """;
        var targetPath = WriteManifest("Package.appxmanifest", targetContent, fixedTimestampUtc: pinnedTime);
        var badSource = WriteManifest("Broken.appxmanifest", "<Package><Unclosed>");

        var engine = new StubBuildEngine();
        var task = new MergeAppxManifest
        {
            BuildEngine = engine,
            SourceManifest = badSource,
            TargetManifest = targetPath,
            AppDisplayName = "ShouldNotBeWritten"
        };

        Assert.False(task.Execute());
        Assert.False(task.WroteTarget);
        Assert.NotEmpty(engine.Errors);
        Assert.Equal(targetContent, File.ReadAllText(targetPath));
        Assert.Equal(pinnedTime, File.GetLastWriteTimeUtc(targetPath));
    }

    [Fact]
    public void MergeAppxManifestTask_UnifiedOverridesAndMerge_DoesNotPingPongOrEmitChurnWarningsOnSecondBuild()
    {
        var targetPath = WriteManifest("Package.appxmanifest", """
            <?xml version="1.0" encoding="utf-8"?>
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
              <Properties>
                <DisplayName>__PROJECT_NAME__</DisplayName>
              </Properties>
              <Applications>
                <Application Id="App">
                  <uap:VisualElements DisplayName="__PROJECT_NAME__" Description="Default" BackgroundColor="#65ADF1">
                    <uap:DefaultTile Wide310x150Logo="Assets\Wide.png" />
                    <uap:DefaultTile Wide310x150Logo="Assets\Wide2.png" />
                    <uap:SplashScreen Image="Assets\Splash.png" />
                    <uap:SplashScreen Image="Assets\Splash2.png" />
                  </uap:VisualElements>
                </Application>
              </Applications>
            </Package>
            """);
        var sourcePath = WriteManifest("AppResources.appxmanifest", """
            <Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
              <Properties>
                <DisplayName>CustomPkgName</DisplayName>
              </Properties>
              <Applications>
                <Application Id="App">
                  <uap:VisualElements DisplayName="AppResources Name" BackgroundColor="#112233">
                    <uap:DefaultTile Wide310x150Logo="Assets\AppWide.png" />
                    <uap:SplashScreen Image="Assets\AppSplash.png" />
                  </uap:VisualElements>
                </Application>
              </Applications>
            </Package>
            """);

        var engine1 = new StubBuildEngine();
        var task1 = new MergeAppxManifest
        {
            BuildEngine = engine1,
            SourceManifest = sourcePath,
            TargetManifest = targetPath,
            AppDisplayName = "ProjectDefault",
            AppDescription = "Custom Description",
            Wide310x150Logo = @"Assets\OverrideWide.png",
            SplashBackgroundColor = "#65ADF1",
            SplashImage = @"Assets\OverrideSplash.png",
            LogMergeDiagnosticsAsWarnings = true
        };
        Assert.True(task1.Execute());
        Assert.True(task1.WroteTarget);

        var doc = XDocument.Load(targetPath);
        var ve = doc.Descendants().Single(e => e.Name.LocalName == "VisualElements");
        Assert.Equal("AppResources Name", (string?)ve.Attribute("DisplayName"));
        Assert.Equal("#112233", (string?)ve.Attribute("BackgroundColor"));
        Assert.Equal("Custom Description", (string?)ve.Attribute("Description"));
        Assert.Equal("ProjectDefault", doc.Descendants().Single(e => e.Name.LocalName == "DisplayName").Value);

        // Build 2: identical task call must NOT rewrite file, NOT change mtime, and NOT emit MM001/MM002 churn warnings.
        var pinnedTime = new DateTime(2024, 8, 9, 10, 11, 12, DateTimeKind.Utc);
        File.SetLastWriteTimeUtc(targetPath, pinnedTime);

        var engine2 = new StubBuildEngine();
        var task2 = new MergeAppxManifest
        {
            BuildEngine = engine2,
            SourceManifest = sourcePath,
            TargetManifest = targetPath,
            AppDisplayName = "ProjectDefault",
            AppDescription = "Custom Description",
            Wide310x150Logo = @"Assets\OverrideWide.png",
            SplashBackgroundColor = "#65ADF1",
            SplashImage = @"Assets\OverrideSplash.png",
            LogMergeDiagnosticsAsWarnings = true
        };
        Assert.True(task2.Execute());
        Assert.False(task2.WroteTarget);
        Assert.Empty(engine2.Warnings);
        Assert.Equal(pinnedTime, File.GetLastWriteTimeUtc(targetPath));
    }
}
