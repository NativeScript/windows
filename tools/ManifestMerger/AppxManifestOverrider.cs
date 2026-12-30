using System;
using System.IO;
using System.Linq;
using System.Xml.Linq;

namespace NativeScript.Windows.ManifestMerger
{
    public sealed class AppxManifestOverrider
    {
        public ManifestOverrideResult ApplyToFile(string manifestPath, ManifestOverrideOptions options)
        {
            if (string.IsNullOrWhiteSpace(manifestPath))
            {
                throw new ArgumentException("Manifest path is required.", nameof(manifestPath));
            }

            if (options == null)
            {
                throw new ArgumentNullException(nameof(options));
            }

            if (!File.Exists(manifestPath))
            {
                return new ManifestOverrideResult(
                    ManifestOverrideStatus.TargetMissing,
                    0,
                    "No target manifest found: " + manifestPath);
            }

            var file = ManifestXmlFile.Load(manifestPath);
            var updatedCount = Apply(file.Document, options);
            if (updatedCount == 0 || !file.WriteIfChanged(manifestPath, file.Document))
            {
                return new ManifestOverrideResult(
                    ManifestOverrideStatus.Unchanged,
                    0,
                    "Manifest overrides already up to date; skipped writing " + manifestPath);
            }

            return new ManifestOverrideResult(
                ManifestOverrideStatus.Updated,
                updatedCount,
                "Applied " + updatedCount + " manifest override(s) to " + manifestPath);
        }

        public int Apply(XDocument document, ManifestOverrideOptions options)
        {
            if (document == null)
            {
                throw new ArgumentNullException(nameof(document));
            }

            if (options == null)
            {
                throw new ArgumentNullException(nameof(options));
            }

            var root = document.Root;
            if (root == null || !ManifestRuleSet.HasLocalName(root, "Package"))
            {
                return 0;
            }

            var updated = 0;

            if (!string.IsNullOrEmpty(options.AppDisplayName))
            {
                foreach (var properties in root.Elements().Where(e => ManifestRuleSet.HasLocalName(e, "Properties")))
                {
                    foreach (var displayName in properties.Elements().Where(e => ManifestRuleSet.HasLocalName(e, "DisplayName")))
                    {
                        if (displayName.HasElements || displayName.Value != options.AppDisplayName)
                        {
                            displayName.Value = options.AppDisplayName!;
                            updated++;
                        }
                    }
                }
            }

            foreach (var applications in root.Elements().Where(e => ManifestRuleSet.HasLocalName(e, "Applications")))
            {
                foreach (var application in applications.Elements().Where(e => ManifestRuleSet.HasLocalName(e, "Application")))
                {
                    foreach (var visualElements in application.Elements().Where(e => ManifestRuleSet.HasLocalName(e, "VisualElements")))
                    {
                        if (SetExistingAttribute(visualElements, "DisplayName", options.AppDisplayName)) updated++;
                        if (SetExistingAttribute(visualElements, "Description", options.AppDescription)) updated++;
                        if (SetExistingAttribute(visualElements, "Square150x150Logo", options.Square150x150Logo)) updated++;
                        if (SetExistingAttribute(visualElements, "Square44x44Logo", options.Square44x44Logo)) updated++;
                        if (SetExistingAttribute(visualElements, "StoreLogo", options.StoreLogo)) updated++;
                        if (SetExistingAttribute(visualElements, "LockScreenLogo", options.LockScreenLogo)) updated++;
                        if (SetExistingAttribute(visualElements, "BackgroundColor", options.SplashBackgroundColor)) updated++;

                        if (!string.IsNullOrEmpty(options.Wide310x150Logo))
                        {
                            foreach (var defaultTile in visualElements.Elements().Where(e => ManifestRuleSet.HasLocalName(e, "DefaultTile")))
                            {
                                if (SetExistingAttribute(defaultTile, "Wide310x150Logo", options.Wide310x150Logo)) updated++;
                            }
                        }

                        if (!string.IsNullOrEmpty(options.SplashImage))
                        {
                            foreach (var splashScreen in visualElements.Elements().Where(e => ManifestRuleSet.HasLocalName(e, "SplashScreen")))
                            {
                                if (SetExistingAttribute(splashScreen, "Image", options.SplashImage)) updated++;
                            }
                        }
                    }
                }
            }

            return updated;
        }

        private static bool SetExistingAttribute(XElement element, string attributeName, string? value)
        {
            if (string.IsNullOrEmpty(value))
            {
                return false;
            }

            var attribute = element.Attribute(attributeName);
            if (attribute == null || attribute.Value == value)
            {
                return false;
            }

            attribute.Value = value!;
            return true;
        }
    }
}
